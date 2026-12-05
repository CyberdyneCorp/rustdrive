//! The in-memory [`SearchIndex`]: evaluates a [`FilterAst`] over the fake database. It is the
//! executable reference of the term semantics documented on the port
//! (`crate::ports::search_index`); the Postgres compiler's tests can compare against it.

use std::cmp::Ordering;
use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_domain::search::{CompareOp, Expr, Field, KeyPath, Literal, Term, Test};
use rustdrive_domain::{FilterAst, Namespace, Node, NodeId};
use serde_json::Value;
use tokio::sync::Mutex;

use super::FakeState;
use crate::error::AppError;
use crate::ports::{SearchCursor, SearchIndex, SearchOrder, SearchScope};

/// Reads the shared fake state, so call it outside a transaction (as use cases must).
#[derive(Debug)]
pub struct FakeSearchIndex {
    db: Arc<Mutex<FakeState>>,
}

impl FakeSearchIndex {
    pub fn new(db: Arc<Mutex<FakeState>>) -> Self {
        Self { db }
    }
}

#[async_trait]
impl SearchIndex for FakeSearchIndex {
    async fn candidates(
        &self,
        scope: &SearchScope,
        filter: &FilterAst,
        order: SearchOrder,
        after: Option<&SearchCursor>,
        limit: usize,
    ) -> Result<Vec<Node>, AppError> {
        let state = self.db.lock().await;
        let eval = Eval {
            state: &state,
            scope,
        };
        let mut hits: Vec<(SearchCursor, &Node)> = state
            .tree
            .nodes
            .values()
            .filter(|n| eval.visible(n, filter.includes_trashed()))
            .filter(|n| eval.expr(filter.root(), n))
            .map(|n| (SearchCursor::of(n, order.key), n))
            .collect();
        let directed = |a: &SearchCursor, b: &SearchCursor| {
            let ord = (&a.value, a.id).cmp(&(&b.value, b.id));
            if order.descending { ord.reverse() } else { ord }
        };
        hits.sort_by(|(a, _), (b, _)| directed(a, b));
        Ok(hits
            .into_iter()
            .filter(|(key, _)| after.is_none_or(|after| directed(key, after) == Ordering::Greater))
            .take(limit)
            .map(|(_, n)| n.clone())
            .collect())
    }
}

struct Eval<'a> {
    state: &'a FakeState,
    scope: &'a SearchScope,
}

impl Eval<'_> {
    /// The port's guarantees: tenant, scope, no drive root, no quarantine, no trash unless
    /// asked.
    fn visible(&self, node: &Node, trashed: bool) -> bool {
        node.tenant == self.scope.tenant
            && node.parent.is_some()
            && !self.state.tree.quarantined.contains(&node.id)
            && (trashed || !node.is_trashed())
            && self.in_scope(node)
    }

    fn in_scope(&self, node: &Node) -> bool {
        self.scope.drives.contains(&node.drive)
            || self.scope.roots.contains(&node.id)
            || self.ancestors(node).any(|a| self.scope.roots.contains(&a))
    }

    /// `node`'s ancestors, nearest first.
    fn ancestors(&self, node: &Node) -> impl Iterator<Item = NodeId> + '_ {
        let nodes = &self.state.tree.nodes;
        std::iter::successors(node.parent, move |id| nodes.get(id).and_then(|n| n.parent))
    }

    fn expr(&self, expr: &Expr, node: &Node) -> bool {
        match expr {
            Expr::And(items) => items.iter().all(|e| self.expr(e, node)),
            Expr::Or(items) => items.iter().any(|e| self.expr(e, node)),
            Expr::Not(inner) => !self.expr(inner, node),
            Expr::Term(term) => self.term(term, node),
        }
    }

    fn term(&self, term: &Term, node: &Node) -> bool {
        let test = &term.test;
        match &term.field {
            Field::Name => text(Some(node.name.as_str()), test),
            Field::Mime => text(node.mime_type.as_deref(), test),
            Field::Owner => text(Some(node.created_by.as_str()), test),
            Field::Parent => node_is(node.parent, test),
            Field::Under => self.ancestors(node).any(|a| node_is(Some(a), test)),
            Field::Created => ordered(&Literal::Time(node.created_at), test),
            Field::Modified => ordered(&Literal::Time(node.updated_at), test),
            Field::Size => ordered(&Literal::Number(size(node)), test),
            Field::Label(name) => self.state.labels.has(node.tenant, node.id, name),
            Field::Starred => self.starred(node),
            Field::Trashed => node.is_trashed(),
            Field::Metadata { namespace, key } => {
                json(self.metadata(node, namespace, key).as_ref(), test)
            }
        }
    }

    fn starred(&self, node: &Node) -> bool {
        let key = (node.tenant, self.scope.caller.clone(), node.id);
        self.state.stars.stars.contains_key(&key)
    }

    fn metadata(&self, node: &Node, namespace: &Namespace, key: &KeyPath) -> Option<Value> {
        let entry = self.state.metadata.doc(node.tenant, node.id, namespace)?;
        let mut value = entry.doc.as_map().get(&key.segments()[0])?;
        for segment in &key.segments()[1..] {
            value = match value {
                Value::Object(map) => map.get(segment)?,
                Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(value.clone())
    }
}

#[allow(
    clippy::cast_precision_loss,
    reason = "sizes up to 2^53 bytes compare exactly, far beyond any file"
)]
fn size(node: &Node) -> f64 {
    node.size as f64
}

fn holds(op: CompareOp, ord: Ordering) -> bool {
    match op {
        CompareOp::Eq => ord == Ordering::Equal,
        CompareOp::Ne => ord != Ordering::Equal,
        CompareOp::Lt => ord == Ordering::Less,
        CompareOp::Le => ord != Ordering::Greater,
        CompareOp::Gt => ord == Ordering::Greater,
        CompareOp::Ge => ord != Ordering::Less,
    }
}

/// Text fields: exact `=`/`!=`/`in`, case-insensitive `~`; no value matches nothing.
fn text(value: Option<&str>, test: &Test) -> bool {
    let Some(value) = value else {
        return false;
    };
    let is = |lit: &Literal| matches!(lit, Literal::String(s) if s == value);
    match test {
        Test::Compare(CompareOp::Eq, lit) => is(lit),
        Test::Compare(CompareOp::Ne, lit) => !is(lit),
        Test::Contains(part) => value.to_lowercase().contains(&part.to_lowercase()),
        Test::In(list) => list.iter().any(is),
        _ => false,
    }
}

fn node_is(value: Option<NodeId>, test: &Test) -> bool {
    matches!(test, Test::Compare(CompareOp::Eq, Literal::Node(id)) if Some(*id) == value)
}

/// Times and sizes: `value <op> literal`.
fn ordered(value: &Literal, test: &Test) -> bool {
    let Test::Compare(op, lit) = test else {
        return false;
    };
    let ord = match (value, lit) {
        (Literal::Time(a), Literal::Time(b)) => Some(a.cmp(b)),
        (Literal::Number(a), Literal::Number(b)) => a.partial_cmp(b),
        _ => None,
    };
    ord.is_some_and(|ord| holds(*op, ord))
}

/// Metadata values: compared only with literals of their JSON type.
fn json(value: Option<&Value>, test: &Test) -> bool {
    let Some(value) = value else {
        return false;
    };
    match test {
        Test::Exists => true,
        Test::Compare(op, lit) => json_cmp(value, lit).is_some_and(|ord| holds(*op, ord)),
        Test::In(list) => list
            .iter()
            .any(|lit| json_cmp(value, lit) == Some(Ordering::Equal)),
        Test::Contains(_) | Test::Present => false,
    }
}

fn json_cmp(value: &Value, lit: &Literal) -> Option<Ordering> {
    match (value, lit) {
        (Value::Number(n), Literal::Number(b)) => n.as_f64()?.partial_cmp(b),
        (Value::String(s), Literal::String(b)) => Some(s.as_str().cmp(b.as_str())),
        (Value::Bool(v), Literal::Bool(b)) => Some(v.cmp(b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
