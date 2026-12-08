//! The `sites.ipns_republish` singleton (task 5.9), on `FakeIpfs`.

use std::time::Duration;

use rustdrive_domain::{SiteState, SiteTarget};

use super::{Env, FILES};
use crate::error::ErrorCode;
use crate::fakes::FakeSingletonLock;
use crate::jobs::SingletonTask;
use crate::ports::{IpfsPort, SingletonLock};
use crate::usecases::sites::ipns::{self, REPUBLISH_INTERVAL, RepublishReport};

async fn tick(env: &Env) -> Result<(), crate::error::AppError> {
    let lock = FakeSingletonLock::default();
    let mut guard = lock
        .try_acquire(ipns::REPUBLISH_NAME)
        .await
        .unwrap()
        .unwrap();
    env.republisher().tick(guard.as_mut()).await
}

#[tokio::test]
async fn every_published_ipfs_site_is_republished_and_lost_keys_are_reimported() {
    let env = Env::new().await;
    let a = env.site(SiteTarget::Ipfs, "first", &FILES).await;
    let b = env.site(SiteTarget::Ipfs, "second", &FILES[..1]).await;
    env.build(&a).await.unwrap();
    env.build(&b).await.unwrap();
    let other = env.site(SiteTarget::Arweave, "elsewhere", &FILES).await;
    env.unpublish(&env.site_row(b.id).await).await;
    let c = env.site(SiteTarget::Ipfs, "third", &FILES).await;
    env.build(&c).await.unwrap();

    // A replaced Kubo: the keys and the records are gone.
    let ipfs = &env.world.ipfs;
    for site in [&a, &c] {
        ipfs.remove_key(&ipns::key_name(site.id)).await.unwrap();
    }
    let report = env.republisher().republish_all().await.unwrap();
    assert_eq!(
        report,
        RepublishReport {
            republished: 2,
            reimported: 2,
            failed: 0
        }
    );
    for site in [&a, &c] {
        let row = env.site_row(site.id).await;
        let resolved = ipfs.resolve(row.ipns_name.as_ref().unwrap()).unwrap();
        assert_eq!(
            resolved,
            (row.ipfs_root_cid.unwrap(), Duration::from_hours(48))
        );
    }
    let report = env.republisher().republish_all().await.unwrap();
    assert_eq!((report.republished, report.reimported), (2, 0));
    assert_eq!(env.site_row(other.id).await.state, SiteState::Building);
    assert_eq!(env.republisher().interval(), REPUBLISH_INTERVAL);
    tick(&env).await.unwrap();
}

#[tokio::test]
async fn an_unreachable_node_stops_the_pass_and_ipfs_off_does_nothing() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Ipfs, "first", &FILES).await;
    env.build(&site).await.unwrap();
    env.world.ipfs.go_down();
    let err = env.republisher().republish_all().await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
    assert!(tick(&env).await.is_err());

    let off = Env::without_publishing().await;
    let report = off.republisher().republish_all().await.unwrap();
    assert_eq!(report, RepublishReport::default());
}

#[tokio::test]
async fn a_site_whose_key_cannot_open_is_counted_and_the_others_still_republish() {
    let env = Env::new().await;
    let a = env.site(SiteTarget::Ipfs, "first", &FILES).await;
    let b = env.site(SiteTarget::Ipfs, "second", &FILES[..1]).await;
    env.build(&a).await.unwrap();
    env.build(&b).await.unwrap();
    let mut broken = env.site_row(a.id).await;
    broken.sealed_ipns_key = env.site_row(b.id).await.sealed_ipns_key;
    env.save(&broken).await;
    env.world
        .ipfs
        .remove_key(&ipns::key_name(a.id))
        .await
        .unwrap();

    let report = env.republisher().republish_all().await.unwrap();
    assert_eq!((report.republished, report.failed), (1, 1));
    let err = tick(&env).await.unwrap_err();
    assert!(err.detail().contains("1 published IPFS sites"), "{err:?}");
}
