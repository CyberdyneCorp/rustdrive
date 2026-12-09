//! Pins on the real node (tasks 2.6 and 7.1): the `ipfs.pin` job, in `sidecar` and `cluster`
//! modes, records for the 1 KiB, 1 MiB and 100 MiB fixtures the CID the pinned Kubo CLI
//! computes for the stored ciphertext; the node holds the pin, and the bytes it serves for the
//! CID are that ciphertext, with no window of the plaintext.

use std::sync::Arc;

use rustdrive_application::RequestContext;
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::ports::{IpfsPinStatus, IpfsPort};
use rustdrive_application::usecases::ipfs::pin::{IpfsJobPorts, PinJob, request_pin};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_domain::{IpfsPin, Permission, PinState};

use crate::nodes;

const KIB: usize = 1024;
const MIB: usize = 1024 * KIB;
/// Task 2.2's fixture set.
const SIZES: [usize; 3] = [KIB, MIB, 100 * MIB];

#[tokio::test(flavor = "multi_thread")]
async fn ipfs_kubo_sidecar_pins_record_the_cli_cid_of_the_ciphertext() {
    let (Some(url), Some(_)) = (nodes::kubo_url(), nodes::kubo_cli()) else {
        eprintln!("RUSTDRIVE_KUBO_URL or RUSTDRIVE_KUBO_CLI is not set: skipping");
        return;
    };
    pins_match_the_cli(nodes::kubo(&url)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ipfs_kubo_cluster_pins_record_the_cli_cid_of_the_ciphertext() {
    let (Some(kubo), Some(cluster)) = (nodes::kubo_url(), nodes::cluster_url()) else {
        eprintln!("RUSTDRIVE_KUBO_URL or RUSTDRIVE_CLUSTER_URL is not set: skipping");
        return;
    };
    nodes::kubo_cli().expect("the CLI");
    pins_match_the_cli(nodes::cluster(&cluster, &kubo)).await;
}

async fn pins_match_the_cli(ipfs: Arc<dyn IpfsPort>) {
    let cli = nodes::kubo_cli().unwrap();
    let mut world = nodes::world();
    // The 100 MiB fixture in one simple upload (the API caps those at 32 MiB).
    world.services.settings.simple_upload_max_bytes = 128 * MIB as u64;
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let mut alice = world.ctx("alice");
    alice.permissions.insert(Permission::PinIpfs);
    let mut publishing = world.publishing();
    publishing.ipfs = Some(ipfs.clone());

    let mut files = Vec::new();
    for size in SIZES {
        let plaintext = nodes::random_bytes(size);
        let name = format!("fixture-{size}.bin");
        let uploaded = upload_bytes(&world, &alice, root.id, &name, &plaintext).await;
        let pin = request_pin(&world.services, &publishing, &alice, uploaded.node.id);
        files.push((pin.await.unwrap(), plaintext));
    }
    let ports = IpfsJobPorts {
        uow: world.services.uow.clone(),
        blobs: world.services.blobs.clone(),
        keys: world.services.keys.clone(),
        clock: world.services.clock.clone(),
        ids: world.services.ids.clone(),
        publishing,
    };
    let runner = nodes::runner(&world, vec![Arc::new(PinJob::new(ports))]);
    assert_eq!(nodes::run_due(&runner).await, SIZES.len());

    for (requested, plaintext) in files {
        let pin = stored(&world, &alice, &requested).await;
        check_pin(&world, &*ipfs, &cli, &pin, &plaintext).await;
    }
}

/// `pin` is pinned under the CLI's CID of its ciphertext, which the node serves; then unpins it.
async fn check_pin(
    world: &FakeWorld,
    ipfs: &dyn IpfsPort,
    cli: &std::path::Path,
    pin: &IpfsPin,
    plaintext: &[u8],
) {
    assert_eq!(pin.state, PinState::Pinned, "{pin:?}");
    let cid = pin.cid.clone().unwrap();
    let ciphertext = ciphertext(world, pin).await;
    let size = plaintext.len();
    assert_ne!(ciphertext.len(), size, "stored bytes are sealed segments");
    let expected = nodes::cli_cid(cli, &ciphertext);
    assert_eq!(expected, cid.as_str(), "{size} bytes");
    assert_eq!(ipfs.pin_status(&cid).await.unwrap(), IpfsPinStatus::Pinned);
    let served = nodes::cat(ipfs, &cid, ciphertext.len() as u64).await;
    assert!(
        served == ciphertext,
        "the node serves the stored ciphertext"
    );
    assert!(!nodes::leaks(&served, plaintext), "no plaintext on IPFS");
    ipfs.unpin(&cid).await.unwrap();
}

async fn stored(world: &FakeWorld, ctx: &RequestContext, pin: &IpfsPin) -> IpfsPin {
    let mut tx = world.services.uow.begin().await.unwrap();
    let found = tx.ipfs_pins().get(ctx.tenant, pin.id).await.unwrap();
    tx.rollback().await.unwrap();
    found.unwrap()
}

/// The stored ciphertext of `pin`'s blob.
async fn ciphertext(world: &FakeWorld, pin: &IpfsPin) -> Vec<u8> {
    let mut tx = world.services.uow.begin().await.unwrap();
    let blob = tx.blobs().get(pin.tenant, pin.blob).await.unwrap().unwrap();
    tx.rollback().await.unwrap();
    world.blobs.object(&blob.object_key).unwrap().to_vec()
}
