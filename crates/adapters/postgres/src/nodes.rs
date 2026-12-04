//! `TreeRepo` (stub; owned by W3-TREE).

use async_trait::async_trait;
use rustdrive_application::AppError;
use rustdrive_application::ports::TreeRepo;
use rustdrive_application::ports::page::{Page, PageRequest};
use rustdrive_application::ports::tree_repo::{ChildQuery, DeletedNode};
use rustdrive_domain::{DriveId, Node, NodeId, NodeName, TenantId, Timestamp, Trash};

use crate::error::pending;
use crate::tx::PgTx;

#[async_trait]
impl TreeRepo for PgTx {
    async fn get(&mut self, _tenant: TenantId, _id: NodeId) -> Result<Option<Node>, AppError> {
        Err(pending("TreeRepo::get"))
    }

    async fn get_for_update(
        &mut self,
        _tenant: TenantId,
        _id: NodeId,
    ) -> Result<Option<Node>, AppError> {
        Err(pending("TreeRepo::get_for_update"))
    }

    async fn find_child(
        &mut self,
        _tenant: TenantId,
        _parent: NodeId,
        _name: &NodeName,
    ) -> Result<Option<Node>, AppError> {
        Err(pending("TreeRepo::find_child"))
    }

    async fn list_children(
        &mut self,
        _tenant: TenantId,
        _parent: NodeId,
        _query: &ChildQuery,
        _page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        Err(pending("TreeRepo::list_children"))
    }

    async fn ancestors(&mut self, _tenant: TenantId, _id: NodeId) -> Result<Vec<NodeId>, AppError> {
        Err(pending("TreeRepo::ancestors"))
    }

    async fn subtree_height(&mut self, _tenant: TenantId, _id: NodeId) -> Result<u16, AppError> {
        Err(pending("TreeRepo::subtree_height"))
    }

    async fn list_subtree(
        &mut self,
        _tenant: TenantId,
        _id: NodeId,
        _page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        Err(pending("TreeRepo::list_subtree"))
    }

    async fn insert(&mut self, _node: &Node) -> Result<(), AppError> {
        Err(pending("TreeRepo::insert"))
    }

    async fn update(&mut self, _node: &Node) -> Result<(), AppError> {
        Err(pending("TreeRepo::update"))
    }

    async fn move_subtree(&mut self, _node: &Node, _parent: NodeId) -> Result<(), AppError> {
        Err(pending("TreeRepo::move_subtree"))
    }

    async fn trash_subtree(
        &mut self,
        _tenant: TenantId,
        _id: NodeId,
        _trash: &Trash,
    ) -> Result<(), AppError> {
        Err(pending("TreeRepo::trash_subtree"))
    }

    async fn restore_subtree(
        &mut self,
        _tenant: TenantId,
        _id: NodeId,
        _parent: NodeId,
        _name: &NodeName,
    ) -> Result<(), AppError> {
        Err(pending("TreeRepo::restore_subtree"))
    }

    async fn list_trash(
        &mut self,
        _tenant: TenantId,
        _drive: DriveId,
        _page: &PageRequest,
    ) -> Result<Page<Node>, AppError> {
        Err(pending("TreeRepo::list_trash"))
    }

    async fn delete_subtree(
        &mut self,
        _tenant: TenantId,
        _id: NodeId,
    ) -> Result<Vec<DeletedNode>, AppError> {
        Err(pending("TreeRepo::delete_subtree"))
    }

    async fn trash_roots_before(
        &mut self,
        _cutoff: Timestamp,
        _limit: u16,
    ) -> Result<Vec<(TenantId, NodeId)>, AppError> {
        Err(pending("TreeRepo::trash_roots_before"))
    }
}
