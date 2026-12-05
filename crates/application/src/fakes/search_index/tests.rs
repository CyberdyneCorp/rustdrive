use rustdrive_domain::search::{Span, ValueKind};
use rustdrive_domain::{
    Label, LabelColor, LabelId, LabelName, MetadataDoc, MetadataEntry, NodeKind, NodeName,
    SubjectId, Trash,
};
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::*;
use crate::fakes::FakeWorld;
use crate::ports::{Clock, SearchOrderKey};

/// alice's drive: `a.pdf` (10 B), `b.txt` (30 B), `docs/` holding `c.pdf` (20 B); a quarantined
/// `q.pdf` and a trashed `t.pdf`. bob's drive holds `d.pdf`. Creation order is a, b, docs, c, q,
/// t, d; `b.txt` was modified last.
struct Fixture {
    world: FakeWorld,
    scope: SearchScope,
    ids: Vec<(&'static str, NodeId)>,
}

impl Fixture {
    async fn new() -> Self {
        let world = FakeWorld::new();
        let (alice_drive, alice_root) = world.personal_drive("alice").await;
        let (_, bob_root) = world.personal_drive("bob").await;
        let epoch = world.clock.now();
        let mut ids = Vec::new();
        let mut nodes = Vec::new();
        let mut seq = 0;
        let mut add = |parent: &Node, name: &'static str, size: u64| {
            seq += 1;
            let at = epoch + Duration::minutes(seq);
            let node = Node {
                id: NodeId::from_uuid(Uuid::from_u128(0x100 + u128::from(seq.unsigned_abs()))),
                parent: Some(parent.id),
                kind: if size == 0 {
                    NodeKind::Folder
                } else {
                    NodeKind::File
                },
                name: NodeName::parse(name).unwrap(),
                depth: parent.depth + 1,
                mime_type: name.contains(".pdf").then(|| "application/pdf".into()),
                size,
                created_at: at,
                updated_at: at,
                ..parent.clone()
            };
            ids.push((name, node.id));
            nodes.push(node.clone());
            node
        };
        add(&alice_root, "a.pdf", 10);
        let mut b = add(&alice_root, "b.txt", 30);
        b.mime_type = Some("text/plain".into());
        b.updated_at = epoch + Duration::hours(1);
        let docs = add(&alice_root, "docs", 0);
        add(&docs, "c.pdf", 20);
        let q = add(&alice_root, "q.pdf", 5);
        let mut t = add(&alice_root, "t.pdf", 5);
        t.trash = Some(Trash {
            at: epoch,
            by: SubjectId::new("alice"),
            root: t.id,
        });
        add(&bob_root, "d.pdf", 40);
        nodes[1] = b;
        nodes[5] = t;
        {
            let state = world.uow.shared_state();
            let mut state = state.lock().await;
            for node in nodes {
                state.tree.nodes.insert(node.id, node);
            }
            state.tree.quarantined.insert(q.id);
        }
        let scope = SearchScope {
            tenant: world.tenant(),
            caller: SubjectId::new("alice"),
            drives: vec![alice_drive.id],
            roots: Vec::new(),
        };
        Self { world, scope, ids }
    }

    fn id(&self, name: &str) -> NodeId {
        self.ids.iter().find(|(n, _)| *n == name).unwrap().1
    }

    /// One call of the port, as the names of the nodes it returns.
    async fn page(
        &self,
        scope: &SearchScope,
        filter: &FilterAst,
        order: SearchOrder,
        after: Option<&SearchCursor>,
        limit: usize,
    ) -> Vec<Node> {
        let index = FakeSearchIndex::new(self.world.uow.shared_state());
        let found = index.candidates(scope, filter, order, after, limit).await;
        found.unwrap()
    }

    /// The names of the matches of `expr`, newest modification first.
    async fn search(&self, expr: Expr) -> Vec<String> {
        self.search_in(&self.scope, expr, SearchOrder::default())
            .await
    }

    async fn search_in(&self, scope: &SearchScope, expr: Expr, order: SearchOrder) -> Vec<String> {
        let filter = FilterAst::new(expr).unwrap();
        names(self.page(scope, &filter, order, None, 100).await)
    }

    async fn state(&self) -> tokio::sync::MutexGuard<'_, FakeState> {
        self.world.uow.state.lock().await
    }
}

fn names(nodes: Vec<Node>) -> Vec<String> {
    nodes
        .into_iter()
        .map(|n| n.name.as_str().to_owned())
        .collect()
}

fn term(field: Field, test: Test) -> Expr {
    Expr::Term(Term::new(field, test, Span::new(0, 1)))
}

fn eq(field: Field, lit: Literal) -> Expr {
    term(field, Test::Compare(CompareOp::Eq, lit))
}

fn text(s: &str) -> Literal {
    Literal::String(s.into())
}

fn meta(key: &str) -> Field {
    Field::Metadata {
        namespace: Namespace::parse("legal.contract").unwrap(),
        key: KeyPath::parse(key).unwrap(),
    }
}

fn by(key: SearchOrderKey, descending: bool) -> SearchOrder {
    SearchOrder { key, descending }
}

#[tokio::test]
async fn only_live_scanned_nodes_of_the_scope_match() {
    let f = Fixture::new().await;
    let pdf = || eq(Field::Mime, text("application/pdf"));
    assert_eq!(f.search(pdf()).await, ["c.pdf", "a.pdf"]);

    let roots = SearchScope {
        drives: Vec::new(),
        roots: vec![f.id("docs"), f.id("d.pdf")],
        ..f.scope.clone()
    };
    let found = f.search_in(&roots, pdf(), SearchOrder::default()).await;
    assert_eq!(
        found,
        ["d.pdf", "c.pdf"],
        "a share root and a folder's descendants"
    );

    let other = SearchScope {
        tenant: f.world.other_tenant(),
        ..f.scope.clone()
    };
    assert_eq!(
        f.search_in(&other, pdf(), SearchOrder::default()).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn naming_trashed_brings_trashed_nodes_in() {
    let f = Fixture::new().await;
    assert_eq!(
        f.search(term(Field::Trashed, Test::Present)).await,
        ["t.pdf"]
    );
    let not_trashed = Expr::not(term(Field::Trashed, Test::Present));
    let all = f.search(not_trashed).await;
    assert_eq!(
        all,
        ["b.txt", "c.pdf", "docs", "a.pdf"],
        "never the quarantined q.pdf"
    );
}

#[tokio::test]
async fn text_terms_compare_exactly_or_by_substring() {
    let f = Fixture::new().await;
    assert_eq!(f.search(eq(Field::Name, text("a.pdf"))).await, ["a.pdf"]);
    let contains = term(Field::Name, Test::Contains("PDF".into()));
    assert_eq!(f.search(contains).await, ["c.pdf", "a.pdf"]);
    let not_pdf = term(
        Field::Mime,
        Test::Compare(CompareOp::Ne, text("application/pdf")),
    );
    assert_eq!(
        f.search(not_pdf).await,
        ["b.txt"],
        "a folder has no type: no match"
    );
    let any = term(Field::Name, Test::In(vec![text("b.txt"), text("docs")]));
    assert_eq!(f.search(any).await, ["b.txt", "docs"]);
    assert_eq!(f.search(eq(Field::Owner, text("alice"))).await.len(), 4);
}

#[tokio::test]
async fn parent_and_under_follow_the_tree() {
    let f = Fixture::new().await;
    let docs = Literal::Node(f.id("docs"));
    assert_eq!(f.search(eq(Field::Parent, docs.clone())).await, ["c.pdf"]);
    assert_eq!(f.search(eq(Field::Under, docs)).await, ["c.pdf"]);
    let root = f.state().await.tree.nodes[&f.id("a.pdf")].parent.unwrap();
    assert_eq!(
        f.search(eq(Field::Under, Literal::Node(root))).await.len(),
        4
    );
}

#[tokio::test]
async fn times_and_sizes_compare_in_order() {
    let f = Fixture::new().await;
    let bigger = term(
        Field::Size,
        Test::Compare(CompareOp::Ge, Literal::Number(20.0)),
    );
    assert_eq!(f.search(bigger).await, ["b.txt", "c.pdf"]);
    let c_created = f.state().await.tree.nodes[&f.id("c.pdf")].created_at;
    let before = term(
        Field::Created,
        Test::Compare(CompareOp::Lt, Literal::Time(c_created)),
    );
    assert_eq!(f.search(before).await, ["b.txt", "docs", "a.pdf"]);
    let since = term(
        Field::Modified,
        Test::Compare(CompareOp::Gt, Literal::Time(c_created)),
    );
    assert_eq!(f.search(since).await, ["b.txt"]);
}

#[tokio::test]
async fn labels_and_stars_are_per_node_and_per_caller() {
    let f = Fixture::new().await;
    {
        let mut state = f.state().await;
        let label = Label {
            id: LabelId::from_uuid(Uuid::from_u128(1)),
            tenant: f.world.tenant(),
            name: LabelName::parse("Finance").unwrap(),
            color: LabelColor::parse("#000000").unwrap(),
            created_by: SubjectId::new("alice"),
            created_at: f.world.clock.now(),
        };
        let on = (label.tenant, f.id("a.pdf"), label.id);
        state.labels.labels.insert((label.tenant, label.id), label);
        state.labels.on_nodes.insert(on);
        let star = |who: &str, node| (f.world.tenant(), SubjectId::new(who), node);
        state.stars.stars.insert(star("alice", f.id("b.txt")), 1);
        state.stars.stars.insert(star("bob", f.id("c.pdf")), 2);
    }
    let finance = term(Field::label("finance").unwrap(), Test::Present);
    assert_eq!(f.search(finance).await, ["a.pdf"]);
    let unknown = term(Field::label("nope").unwrap(), Test::Present);
    assert_eq!(f.search(unknown).await, Vec::<String>::new());
    assert_eq!(
        f.search(term(Field::Starred, Test::Present)).await,
        ["b.txt"]
    );
}

#[tokio::test]
async fn metadata_terms_compare_values_of_their_json_type() {
    let f = Fixture::new().await;
    let put = |name: &str, doc: Value| MetadataEntry {
        tenant: f.world.tenant(),
        node: f.id(name),
        namespace: Namespace::parse("legal.contract").unwrap(),
        doc: MetadataDoc::parse(doc, 65_536).unwrap(),
        schema_version: None,
        revision: 1,
        updated_by: SubjectId::new("alice"),
        updated_at: f.world.clock.now(),
    };
    {
        let mut state = f.state().await;
        for entry in [
            put(
                "a.pdf",
                json!({"status": "signed", "value": 100, "party": {"name": "Acme"}}),
            ),
            put(
                "b.txt",
                json!({"status": "draft", "value": "100", "flag": null}),
            ),
        ] {
            let key = (entry.tenant, entry.node, entry.namespace.clone());
            state.metadata.docs.insert(key, entry);
        }
    }
    assert_eq!(
        f.search(eq(meta("status"), text("signed"))).await,
        ["a.pdf"]
    );
    let big = term(
        meta("value"),
        Test::Compare(CompareOp::Gt, Literal::Number(50.0)),
    );
    assert_eq!(
        f.search(big).await,
        ["a.pdf"],
        "the string \"100\" is not a number"
    );
    assert_eq!(
        f.search(eq(meta("party.name"), text("Acme"))).await,
        ["a.pdf"]
    );
    assert_eq!(f.search(term(meta("flag"), Test::Exists)).await, ["b.txt"]);
    let any = term(meta("status"), Test::In(vec![text("draft"), text("void")]));
    assert_eq!(f.search(any).await, ["b.txt"]);
    let not_signed = term(meta("status"), Test::Compare(CompareOp::Ne, text("signed")));
    assert_eq!(
        f.search(not_signed).await,
        ["b.txt"],
        "a missing key matches nothing"
    );
    let negated = Expr::not(eq(meta("status"), text("signed")));
    assert_eq!(
        f.search(negated).await,
        ["b.txt", "c.pdf", "docs"],
        "NOT negates the term"
    );
    assert!(Literal::Number(1.0).fits(ValueKind::Json));
}

#[tokio::test]
async fn boolean_structure_combines_terms() {
    let f = Fixture::new().await;
    let pdf = eq(Field::Mime, text("application/pdf"));
    let small = term(
        Field::Size,
        Test::Compare(CompareOp::Lt, Literal::Number(15.0)),
    );
    assert_eq!(
        f.search(Expr::and(vec![pdf.clone(), small.clone()])).await,
        ["a.pdf"]
    );
    let either = Expr::or(vec![eq(Field::Name, text("docs")), small]);
    assert_eq!(f.search(either).await, ["docs", "a.pdf"]);
    assert_eq!(f.search(Expr::not(pdf)).await, ["b.txt", "docs"]);
}

#[tokio::test]
async fn order_and_cursor_page_through_every_match_once() {
    let f = Fixture::new().await;
    let everything = FilterAst::new(Expr::not(term(Field::Trashed, Test::Present))).unwrap();
    for order in [
        by(SearchOrderKey::Name, false),
        by(SearchOrderKey::Size, true),
        by(SearchOrderKey::Created, false),
        SearchOrder::default(),
    ] {
        let all = names(f.page(&f.scope, &everything, order, None, 100).await);
        let mut paged = Vec::new();
        let mut after: Option<SearchCursor> = None;
        loop {
            let page = f
                .page(&f.scope, &everything, order, after.as_ref(), 3)
                .await;
            let Some(last) = page.last() else { break };
            after = Some(SearchCursor::of(last, order.key));
            paged.extend(names(page));
        }
        assert_eq!(paged, all, "{order:?}");
    }
    let sorted = |key, descending| f.page(&f.scope, &everything, by(key, descending), None, 100);
    let by_name = names(sorted(SearchOrderKey::Name, false).await);
    assert_eq!(by_name, ["a.pdf", "b.txt", "c.pdf", "docs"]);
    let by_size = names(sorted(SearchOrderKey::Size, true).await);
    assert_eq!(by_size, ["b.txt", "c.pdf", "a.pdf", "docs"]);
}
