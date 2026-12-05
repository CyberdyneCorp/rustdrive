//! Comments and their mentions (`comments`, `comment_mentions`, design D-3.5). Reached through
//! [`crate::uow::Tx::comments`].
//!
//! Threads are one level deep: the use case normalizes a reply to a reply to the thread's root
//! before [`CommentRepo::insert`], and a reply names the root as both thread and parent. A
//! reply always sits on its root's file.
//!
//! A deleted root that has replies stays as a row without a body ([`CommentRepo::update`]);
//! other deletions remove the row ([`CommentRepo::delete`]). The two are told apart with
//! [`CommentRepo::reply_count`], which locks the root first: a reply inserted meanwhile waits
//! for the deleting transaction and then fails with 409 `conflict` (its thread is gone), and a
//! reply committed first is counted. Should a count still go stale, `delete` fails with 409
//! `conflict` (the replies' foreign keys forbid it) and never takes a reply with it. Deleting
//! the file removes every thread at once.

use async_trait::async_trait;
use rustdrive_domain::{Comment, CommentId, NodeId, TenantId};

use crate::error::AppError;
use crate::ports::page::{Page, PageRequest};

/// A thread: its root and every reply, oldest reply first.
#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub root: Comment,
    pub replies: Vec<Comment>,
}

#[async_trait]
pub trait CommentRepo: Send {
    /// Stores the comment and its mentions. A reply whose root is gone (deleted since it was
    /// read) is 409 `conflict`.
    async fn insert(&mut self, comment: &Comment) -> Result<(), AppError>;

    async fn get(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError>;

    /// Like [`Self::get`], locking the comment until the transaction ends (edits, resolution
    /// and deletion read it this way).
    async fn get_for_update(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<Option<Comment>, AppError>;

    /// The file's threads, newest root first (then by ID), keeping only resolved (`true`) or
    /// open (`false`) threads when `resolved` is set.
    async fn list_threads(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        resolved: Option<bool>,
        page: &PageRequest,
    ) -> Result<Page<Thread>, AppError>;

    /// Stores body, mentions, `edited_at`, `deleted_at` and resolution of `comment`; returns
    /// whether it existed.
    async fn update(&mut self, comment: &Comment) -> Result<bool, AppError>;

    /// Removes the comment and its mentions; returns whether it existed. A root that still has
    /// replies is never removed: 409 `conflict`, the stored rows unchanged.
    async fn delete(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        id: CommentId,
    ) -> Result<bool, AppError>;

    /// How many replies the thread rooted at `root` has (a root with replies is kept on
    /// deletion). Locks the root until the transaction ends, so no reply can join the thread
    /// between this count and the root's deletion.
    async fn reply_count(
        &mut self,
        tenant: TenantId,
        node: NodeId,
        root: CommentId,
    ) -> Result<u32, AppError>;
}
