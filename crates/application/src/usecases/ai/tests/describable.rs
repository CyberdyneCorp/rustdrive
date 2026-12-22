//! `canDescribe` (AI18): only where asking would be accepted, and nothing asked while it is off.

use std::collections::BTreeSet;

use rustdrive_domain::{Access, DriveRole, Scope};

use super::*;

impl Env {
    async fn describable_for(&self, who: &str, nodes: &[&Node]) -> BTreeSet<NodeId> {
        let ctx = self.world.ctx(who);
        describable(self.s(), &ctx, nodes.iter().copied()).await
    }
}

#[tokio::test]
async fn the_files_that_may_be_described_are_told_from_the_others() {
    let env = env().await;
    let (letters, secret) = (env.folder("letters").await, env.folder("secret").await);
    let text = env.upload("a.txt", TEXT).await;
    let photo = env.upload_in(letters.id, "b.png", PNG).await;
    let archive = env.upload("c.zip", b"PK\x03\x04 an archive").await;
    let hidden = env.upload_in(secret.id, "d.txt", b"a secret text").await;
    env.set_confidential(secret.id, true).await;
    let old = env.upload("e.txt", b"an old text").await;
    env.trash(old.id).await;
    let old = env.world.uow.state().await.tree.nodes[&old.id].clone();
    let page = [&letters, &secret, &text, &photo, &archive, &hidden, &old];
    let found = env.describable_for("alice", &page).await;
    assert_eq!(found, BTreeSet::from([text.id, photo.id]));
    // It says what asking answers.
    for file in [&text, &photo, &archive, &hidden, &old] {
        let accepted = env.ask(file.id).await.is_ok();
        assert_eq!(accepted, found.contains(&file.id), "{:?}", file.name);
    }
}

#[tokio::test]
async fn readers_strangers_and_tokens_that_cannot_write_may_describe_nothing() {
    let env = env().await;
    let (drive, root) = env.world.shared_drive("Team", "alice").await;
    env.world
        .authz
        .grant_drive("victor", drive.id, Access::Read);
    env.world
        .add_member(drive.id, "edith", DriveRole::Member)
        .await;
    let file = env.upload_in(root.id, "a.txt", TEXT).await;
    let all = BTreeSet::from([file.id]);
    assert_eq!(env.describable_for("edith", &[&file]).await, all);
    for who in ["victor", "mallory"] {
        assert!(env.describable_for(who, &[&file]).await.is_empty(), "{who}");
    }
    let mut reader = env.world.ctx("alice");
    reader.scopes.retain(|s| *s == Scope::Read);
    assert!(describable(env.s(), &reader, [&file]).await.is_empty());
}

#[tokio::test]
async fn nothing_may_be_described_without_the_switch_or_a_consent_in_force() {
    let mut env = env().await;
    let file = env.upload("a.txt", TEXT).await;
    let photo = env.upload("b.png", PNG).await;
    env.world.services.settings.ai.pictures = false;
    let found = env.describable_for("alice", &[&file, &photo]).await;
    assert_eq!(found, BTreeSet::from([file.id]), "no decoder");
    env.world.services.settings.ai.enabled = false;
    assert!(env.describable_for("alice", &[&file]).await.is_empty());
    env.world.services.settings.ai.enabled = true;
    withdraw_consent(env.s(), &env.world.admin_ctx("admin"))
        .await
        .unwrap();
    assert!(env.describable_for("alice", &[&file]).await.is_empty());
}
