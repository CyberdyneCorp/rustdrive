//! The `direct` transport against arlocal (task 3.9) and arbundles' verifier on the items the
//! adapter writes (task 1.2). Every test is named `arlocal_*`: `decentral.yml` runs them with
//! `RUSTDRIVE_ARLOCAL_URL` set (a missing arlocal then fails them); without it they skip.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use futures::TryStreamExt;
use rustdrive_application::ports::{
    ArweavePort, DataItem, ItemData, ItemPage, ItemQuery, ItemStatus, ManifestOptions, SiteItem,
    Tag,
};
use rustdrive_arweave::{ArweaveAdapter, ArweaveSettings, Transport, ans104, items};
use rustdrive_domain::{ArweaveId, SitePath};

use common::{get, relaxed_egress, unique, wallet};

fn arlocal_url() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_ARLOCAL_URL").ok()?;
    Some(url.trim_end_matches('/').to_owned())
}

/// The adapter on arlocal, with the test wallet funded; `None` (skip) without arlocal.
async fn adapter() -> Option<(ArweaveAdapter, String)> {
    let Some(url) = arlocal_url() else {
        eprintln!("RUSTDRIVE_ARLOCAL_URL is not set: skipping");
        return None;
    };
    let wallet = wallet();
    let egress = relaxed_egress();
    let mint = format!("{url}/mint/{}/1000000000000000", wallet.address());
    assert_eq!(
        get(&*egress, &mint).await.0,
        200,
        "arlocal is not reachable"
    );
    let settings = ArweaveSettings {
        gateway_url: url.clone(),
        transport: Transport::Direct,
        wallet: Some(wallet),
        wallet_address: None,
    };
    Some((ArweaveAdapter::new(settings, egress).unwrap(), url))
}

fn item(run: &str, label: &str, data: &[u8]) -> DataItem {
    DataItem {
        tags: vec![
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Test-Run", run),
            Tag::new("Label", label),
        ],
        data: ItemData::Bytes(Bytes::copy_from_slice(data)),
    }
}

/// Mines until `submission` has `threshold` confirmations.
async fn mine_until_confirmed(
    adapter: &ArweaveAdapter,
    url: &str,
    submission: &rustdrive_application::ports::Submission,
    threshold: u32,
) -> u32 {
    let egress = relaxed_egress();
    for _ in 0..20 {
        get(&*egress, &format!("{url}/mine")).await;
        let status = adapter.status(submission).await.unwrap();
        if let ItemStatus::Confirmed { confirmations } = status
            && confirmations >= threshold
        {
            return confirmations;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("not confirmed after 20 blocks");
}

/// arlocal unbundles a chunked bundle after its transaction is posted: reads of its items are
/// retried briefly.
async fn fetch_eventually(adapter: &ArweaveAdapter, id: &ArweaveId) -> Bytes {
    for _ in 0..50 {
        if let Ok(body) = adapter.fetch_item(id).await {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{id} is never served");
}

async fn query_eventually(adapter: &ArweaveAdapter, query: &ItemQuery, count: usize) -> ItemPage {
    for _ in 0..50 {
        let page = adapter.query(query).await.unwrap();
        if page.items.len() >= count {
            return page;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the query never finds {count} items");
}

#[tokio::test]
async fn arlocal_a_direct_submission_is_mined_fetched_and_found_by_tag() {
    let Some((adapter, url)) = adapter().await else {
        return;
    };
    let run = unique("direct");
    // One item over a chunk boundary, so the bundle takes several `POST /chunk` calls.
    let large: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
    let items = vec![
        item(&run, "small", b"{\"seq\":1}"),
        item(&run, "large", &large),
        item(&run, "after", b"{\"seq\":3}"),
    ];
    let price = adapter.price(1000).await.unwrap();
    assert!(price.get() > 0);

    let submission = adapter.submit(items).await.unwrap();
    assert_eq!(submission.item_ids.len(), 3);
    let bundle = submission
        .bundle_tx
        .clone()
        .expect("direct submissions have a bundle");
    assert!(matches!(
        adapter.status(&submission).await.unwrap(),
        ItemStatus::Pending | ItemStatus::Confirmed { .. }
    ));
    assert!(mine_until_confirmed(&adapter, &url, &submission, 1).await >= 1);
    assert_ne!(bundle, submission.item_ids[0]);

    // Both small items read back, the second one past the large item in the bundle.
    let small = fetch_eventually(&adapter, &submission.item_ids[0]).await;
    assert_eq!(&small[..], b"{\"seq\":1}");
    let after = fetch_eventually(&adapter, &submission.item_ids[2]).await;
    assert_eq!(&after[..], b"{\"seq\":3}");
    let query = ItemQuery {
        tags: vec![
            Tag::new("App-Name", "Rustdrive"),
            Tag::new("Test-Run", &run),
        ],
        owner: adapter.wallet_address().unwrap(),
        after: None,
    };
    let page = query_eventually(&adapter, &query, 3).await;
    let mut found: Vec<_> = page.items.iter().map(|i| i.id.clone()).collect();
    found.sort();
    let mut expected = submission.item_ids.clone();
    expected.sort();
    assert_eq!(found, expected);
    let large_ref = page
        .items
        .iter()
        .find(|i| i.id == submission.item_ids[1])
        .unwrap();
    assert!(large_ref.tags.contains(&Tag::new("Label", "large")));
    let err = adapter
        .fetch_item(&submission.item_ids[1])
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        rustdrive_application::error::ErrorCode::PayloadTooLarge,
        "fetch_item reads small items only"
    );
}

#[tokio::test]
async fn arlocal_an_unknown_submission_is_not_found() {
    let Some((adapter, _)) = adapter().await else {
        return;
    };
    let unknown = ArweaveId::parse("x".repeat(43)).unwrap();
    let submission = rustdrive_application::ports::Submission {
        item_ids: vec![unknown.clone()],
        bundle_tx: Some(unknown),
    };
    assert_eq!(
        adapter.status(&submission).await.unwrap(),
        ItemStatus::NotFound
    );
}

/// Where arlocal's npm install keeps arbundles (`decentral.yml` installs it in `.compat/`).
fn node_modules() -> PathBuf {
    std::env::var_os("RUSTDRIVE_ARBUNDLES_MODULES").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.compat/arlocal/node_modules"),
        PathBuf::from,
    )
}

/// Items and a bundle written by the adapter pass arbundles' own verifier.
#[tokio::test]
async fn arlocal_data_items_verify_with_arbundles() {
    let modules = node_modules();
    if !modules.join("arbundles").exists() {
        assert!(
            arlocal_url().is_none(),
            "arbundles is missing from {}",
            modules.display()
        );
        eprintln!("arbundles is not installed: skipping");
        return;
    }
    let wallet = wallet();
    let dir = tempfile::tempdir().unwrap();
    let mut signed = Vec::new();
    for (i, data) in [&b"{\"sha256\":\"ab\"}"[..], &[7u8; 5000][..]]
        .iter()
        .enumerate()
    {
        let tags = vec![
            Tag::new("Content-Type", "application/octet-stream"),
            Tag::new("Seq", i.to_string()),
        ];
        let item = DataItem {
            tags,
            data: ItemData::Bytes(Bytes::copy_from_slice(data)),
        };
        signed.push(items::sign(&wallet, item).await.unwrap());
    }
    let mut args = Vec::new();
    let mut bundle = ans104::bundle_header(
        &signed
            .iter()
            .map(|s| (s.len(), s.raw_id))
            .collect::<Vec<_>>(),
    );
    for (i, item) in signed.iter().enumerate() {
        let parts: Vec<Bytes> = item.open().await.unwrap().try_collect().await.unwrap();
        let bytes = parts.concat();
        bundle.extend_from_slice(&bytes);
        let path = dir.path().join(format!("item-{i}.bin"));
        std::fs::write(&path, &bytes).unwrap();
        args.push(format!("item:{}", path.display()));
    }
    let path = dir.path().join("bundle.bin");
    std::fs::write(&path, &bundle).unwrap();
    args.push(format!("bundle:{}", path.display()));

    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/verify-items.cjs");
    let output = std::process::Command::new("node")
        .arg(script)
        .arg(&modules)
        .args(&args)
        .output()
        .expect("node runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for item in &signed {
        assert!(stdout.contains(item.id.as_str()), "{stdout}");
    }
    assert_eq!(stdout.lines().count(), 3);
}

/// What W2-SITES-BUILD builds on: files and their path manifest in one submission. arlocal
/// (which has no `/raw`, so `fetch_item` falls back to `/{id}`) serves a manifest's index at
/// the manifest's ID (and `<manifest>/<path>`, which task 5.5
/// checks); it unbundles after the bundle is posted, so the read is retried briefly.
#[tokio::test]
async fn arlocal_a_site_submission_carries_its_manifest() {
    let Some((adapter, url)) = adapter().await else {
        return;
    };
    let run = unique("site");
    let file = |path: &str, body: &str| SiteItem {
        path: SitePath::from_request(path).unwrap(),
        item: DataItem {
            tags: vec![
                Tag::new("Content-Type", "text/html"),
                Tag::new("Test-Run", &run),
            ],
            data: ItemData::Bytes(Bytes::from(body.to_owned())),
        },
    };
    let files = vec![
        file("index.html", "<h1>home</h1>"),
        file("about/index.html", "<h1>about</h1>"),
    ];
    let options = ManifestOptions {
        index: SitePath::from_request("index.html").unwrap(),
        fallback: true,
    };
    let site = adapter.submit_site(files, options).await.unwrap();
    assert_eq!(site.files.item_ids.len(), 3, "two files, then the manifest");
    assert_eq!(site.files.item_ids.last(), Some(&site.manifest_id));
    mine_until_confirmed(&adapter, &url, &site.files, 1).await;
    let served = fetch_eventually(&adapter, &site.manifest_id).await;
    assert_eq!(&served[..], b"<h1>home</h1>");
    let about = fetch_eventually(&adapter, &site.files.item_ids[1]).await;
    assert_eq!(&about[..], b"<h1>about</h1>");
}
