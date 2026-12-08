//! The IPFS target (task 5.4) and its unpublish job (task 5.6), on `FakeIpfs`.

use std::time::Duration;

use rustdrive_domain::{EventKind, SiteState, SiteTarget};

use super::{Env, FILES};
use crate::error::ErrorCode;
use crate::fakes::FakeIpfs;
use crate::ports::IpfsPort;
use crate::uow::UnitOfWork;
use crate::usecases::sites::ipns::{self, UNPUBLISHED_LIFETIME};

async fn key_names(env: &Env) -> Vec<String> {
    let keys = env.world.ipfs.list_keys().await.unwrap();
    keys.into_iter().map(|k| k.name).collect()
}

#[tokio::test]
async fn a_three_file_folder_becomes_a_pinned_directory_behind_its_ipns_name() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    env.build(&site).await.unwrap();

    let built = env.site_row(site.id).await;
    assert_eq!(built.state, SiteState::Published);
    let root = built.ipfs_root_cid.clone().unwrap();
    let name = built.ipns_name.clone().unwrap();
    let ipfs = &env.world.ipfs;
    let mut paths = ipfs.directory(&root).unwrap();
    paths.sort();
    assert_eq!(paths, ["docs/guide.html", "index.html", "style.css"]);
    assert!(ipfs.pins().contains(&root));
    assert_eq!(ipfs.resolve(&name), Some((root, Duration::from_hours(48))));
    // A published site is plaintext by design: the confirmed publish path.
    for (_, content) in FILES {
        assert_eq!(ipfs.content(&FakeIpfs::cid_of(content)).unwrap(), content);
    }
    assert_eq!(key_names(&env).await, [ipns::key_name(site.id)]);

    let events = env.events(EventKind::SitePublished).await;
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!(e.audited);
    assert_eq!(e.node, Some(site.folder));
    assert_eq!(e.actor.as_ref().unwrap().as_str(), "alice");
    assert_eq!(e.payload["state"], "published");
    assert_eq!(e.payload["fileCount"], 3);
    assert_eq!(e.payload["url"], format!("ipns://{}", name.as_str()));
    assert!(e.payload["dnslinkRecord"].is_null());
}

#[tokio::test]
async fn the_ipns_key_is_sealed_in_the_site_and_opens_for_that_site_only() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    env.build(&site).await.unwrap();
    let built = env.site_row(site.id).await;
    let key = env.ports.open_key(&built).await.unwrap();
    assert_eq!(key.expose().len(), ipns::KEY_BYTES);
    let sealed = built.sealed_ipns_key.clone().unwrap();
    assert!(
        !sealed
            .windows(key.expose().len())
            .any(|w| w == key.expose())
    );

    let mut moved = env.site(SiteTarget::Ipfs, "copycat", &FILES).await;
    moved.sealed_ipns_key = Some(sealed);
    moved.ipns_kek_version = built.ipns_kek_version;
    let err = env.ports.open_key(&moved).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Integrity);
}

#[tokio::test]
async fn a_custom_domain_gets_its_dnslink_record() {
    let env = Env::new().await;
    let mut site = env.site(SiteTarget::Ipfs, "docs", &FILES).await;
    site.custom_domain = Some("docs.example.com".into());
    env.save(&site).await;
    env.build(&site).await.unwrap();

    let name = env.site_row(site.id).await.ipns_name.unwrap();
    let events = env.events(EventKind::SitePublished).await;
    let payload = &events[0].payload;
    assert_eq!(payload["url"], "https://docs.example.com");
    assert_eq!(
        payload["dnslinkRecord"],
        format!(
            "_dnslink.docs.example.com TXT \"dnslink=/ipns/{}\"",
            name.as_str()
        )
    );
}

#[tokio::test]
async fn a_republish_keeps_the_name_and_swaps_the_pinned_root() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    env.build(&site).await.unwrap();
    let first = env.site_row(site.id).await;
    let old_root = first.ipfs_root_cid.clone().unwrap();

    let again = env
        .republish(&first, &[("index.html", b"<h1>Handbook v2</h1>")])
        .await;
    env.build(&again).await.unwrap();

    let second = env.site_row(site.id).await;
    let new_root = second.ipfs_root_cid.clone().unwrap();
    assert_ne!(new_root, old_root);
    assert_eq!(second.ipns_name, first.ipns_name);
    assert_eq!(second.sealed_ipns_key, first.sealed_ipns_key);
    let pins = env.world.ipfs.pins();
    assert!(pins.contains(&new_root) && !pins.contains(&old_root));
    let resolved = env.world.ipfs.resolve(second.ipns_name.as_ref().unwrap());
    assert_eq!(resolved.unwrap().0, new_root);
    assert_eq!(env.events(EventKind::SitePublished).await.len(), 2);
}

#[tokio::test]
async fn a_superseded_or_unpublished_snapshot_builds_nothing() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    let newer = env.republish(&site, &FILES[..1]).await;
    env.build(&site).await.unwrap();
    assert!(env.world.ipfs.pins().is_empty());
    assert_eq!(env.site_row(site.id).await, newer);

    env.unpublish(&newer).await;
    env.build(&newer).await.unwrap();
    assert!(env.world.ipfs.pins().is_empty());
    assert_eq!(key_names(&env).await.len(), 0);
    assert_eq!(env.events(EventKind::SitePublished).await.len(), 0);
}

#[tokio::test]
async fn shredded_content_fails_the_build_without_touching_ipfs() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    let file = {
        let mut tx = env.world.uow.begin().await.unwrap();
        let snapshot = site.current_snapshot.unwrap();
        let index = rustdrive_domain::SitePath::from_request("index.html").unwrap();
        let file = tx
            .site_snapshots()
            .file(env.world.tenant(), snapshot, &index)
            .await;
        tx.blobs()
            .destroy(
                env.world.tenant(),
                file.as_ref().unwrap().as_ref().unwrap().blob,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        file
    };
    assert!(file.unwrap().is_some());
    env.build(&site).await.unwrap();

    assert_eq!(env.site_row(site.id).await.state, SiteState::Failed);
    assert!(env.world.ipfs.pins().is_empty());
    let failed = env.events(EventKind::SitePublishFailed).await;
    assert_eq!(failed.len(), 1);
    assert!(failed[0].audited);
    assert_eq!(failed[0].payload["reason"], "content_destroyed");
    assert_eq!(failed[0].payload["refunded"], false);
}

#[tokio::test]
async fn an_unreachable_node_or_ipfs_off_retries_the_build() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    env.world.ipfs.go_down();
    let err = env.build(&site).await.unwrap_err();
    assert!(err.retryable, "{err}");
    assert_eq!(env.site_row(site.id).await.state, SiteState::Building);
    env.world.ipfs.come_back();
    env.build(&site).await.unwrap();
    assert_eq!(env.site_row(site.id).await.state, SiteState::Published);

    let off = Env::without_publishing().await;
    let site = off.site(SiteTarget::Ipfs, "offline", &FILES).await;
    let err = off.build(&site).await.unwrap_err();
    assert!(
        err.retryable && err.message.starts_with("unavailable"),
        "{err}"
    );
}

#[tokio::test]
async fn unpublish_points_the_name_at_an_empty_directory_and_removes_the_key() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "handbook", &FILES).await;
    env.build(&site).await.unwrap();
    let built = env.site_row(site.id).await;
    let unpublished = env.unpublish(&built).await;
    env.run_unpublish(&unpublished).await.unwrap();

    let ipfs = &env.world.ipfs;
    let (target, lifetime) = ipfs.resolve(built.ipns_name.as_ref().unwrap()).unwrap();
    assert_eq!(ipfs.directory(&target).unwrap(), Vec::<String>::new());
    assert_eq!(lifetime, UNPUBLISHED_LIFETIME);
    assert!(!ipfs.pins().contains(built.ipfs_root_cid.as_ref().unwrap()));
    assert_eq!(key_names(&env).await.len(), 0);
    // Running it again changes nothing.
    env.run_unpublish(&unpublished).await.unwrap();
    // A live site's job does nothing.
    let live = env.site(SiteTarget::Ipfs, "live", &FILES).await;
    env.build(&live).await.unwrap();
    env.run_unpublish(&live).await.unwrap();
    assert!(
        ipfs.pins()
            .contains(env.site_row(live.id).await.ipfs_root_cid.as_ref().unwrap())
    );
}

#[tokio::test]
async fn unpublish_keeps_a_root_another_published_site_uses() {
    let env = Env::new().await;
    let a = env.site(SiteTarget::Ipfs, "first", &FILES).await;
    let b = env.site(SiteTarget::Ipfs, "second", &FILES).await;
    env.build(&a).await.unwrap();
    env.build(&b).await.unwrap();
    let root = env.site_row(a.id).await.ipfs_root_cid.unwrap();
    assert_eq!(env.site_row(b.id).await.ipfs_root_cid.as_ref(), Some(&root));

    let gone = env.unpublish(&a).await;
    env.run_unpublish(&gone).await.unwrap();
    assert!(env.world.ipfs.pins().contains(&root));
    assert_eq!(key_names(&env).await, [ipns::key_name(b.id)]);
}

#[tokio::test]
async fn unpublishing_a_site_that_never_built_or_lost_its_kek_still_cleans_up() {
    let env = Env::new().await;
    let never = env.site(SiteTarget::Ipfs, "never", &FILES).await;
    let never = env.unpublish(&never).await;
    env.run_unpublish(&never).await.unwrap();

    let site = env.site(SiteTarget::Ipfs, "shredded", &FILES).await;
    env.build(&site).await.unwrap();
    let built = env.site_row(site.id).await;
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.tenants()
        .set_kek_state(
            env.world.tenant(),
            built.ipns_kek_version.unwrap(),
            rustdrive_domain::KekState::Destroyed,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    env.world.services.keys.invalidate(env.world.tenant());
    let gone = env.unpublish(&built).await;
    env.run_unpublish(&gone).await.unwrap();
    assert!(env.world.ipfs.pins().is_empty());
    assert_eq!(key_names(&env).await.len(), 0);
}
