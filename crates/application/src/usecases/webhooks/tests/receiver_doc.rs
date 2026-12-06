//! Task 3.8: the receiver example of `docs/api/webhooks.md` verifies a delivery the delivery
//! job signed. The test runs the document's Python block itself (`python3` on `PATH`), so the
//! example cannot drift from the server's signing.

use std::path::{Path, PathBuf};
use std::process::Command;

use rustdrive_domain::{EventKind, WebhookFilter};
use serde_json::json;

use super::Env;
use crate::ports::Clock;
use crate::ports::egress_client::EgressRequest;

const DOC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api/webhooks.md");

/// The one fenced `python` block of the "Verifying a delivery" section.
fn receiver_example() -> String {
    let doc = std::fs::read_to_string(DOC).expect("docs/api/webhooks.md");
    let section = doc
        .split("## Verifying a delivery")
        .nth(1)
        .expect("the doc has a \"Verifying a delivery\" section");
    let code = section.split("```python\n").nth(1).expect("a python block");
    code.split("\n```").next().unwrap().to_owned()
}

/// Calls the example's `verify` on the delivery in `case` and returns what it answered.
fn run_verify(example: &Path, case: &serde_json::Value, dir: &Path) -> bool {
    let case_file = dir.join("case.json");
    std::fs::write(&case_file, case.to_string()).unwrap();
    let harness = "import json, sys\n\
        ns = {'__name__': 'receiver'}\n\
        exec(open(sys.argv[1]).read(), ns)\n\
        c = json.load(open(sys.argv[2]))\n\
        print(ns['verify'](c['secret'], c['headers'], c['body'].encode(), now=c['now']))\n";
    let out = Command::new("python3")
        .args(["-I", "-c", harness])
        .arg(example)
        .arg(&case_file)
        .output()
        .expect("python3 runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    match stdout.trim() {
        "True" => true,
        "False" => false,
        other => panic!("verify answered {other:?}"),
    }
}

fn headers_of(request: &EgressRequest) -> serde_json::Map<String, serde_json::Value> {
    let pairs = request.headers.iter();
    pairs
        .map(|(n, v)| (n.to_ascii_lowercase(), json!(v)))
        .collect()
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn the_documented_receiver_verifies_a_captured_delivery() {
    let env = Env::new().await;
    let filter = WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    };
    let (_, secret) = env.subscribe("alice", filter).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    env.run_queued().await;
    let requests = env.egress.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];

    let dir = TempDir(std::env::temp_dir().join(format!("rd-receiver-{}", uuid::Uuid::new_v4())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let example = dir.0.join("receiver.py");
    std::fs::write(&example, receiver_example()).unwrap();

    let now = env.world.clock.now().unix_timestamp();
    let body = String::from_utf8(request.body.to_vec()).unwrap();
    let headers = headers_of(request);
    let case = |secret: &str, body: &str, now: i64| json!({"secret": secret, "headers": headers, "body": body, "now": now});
    assert!(
        run_verify(&example, &case(secret.expose(), &body, now), &dir.0),
        "the example accepts the delivery as signed"
    );
    assert!(!run_verify(
        &example,
        &case(secret.expose(), &format!("{body} "), now),
        &dir.0
    ));
    let other = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    assert!(!run_verify(&example, &case(other, &body, now), &dir.0));
    assert!(
        !run_verify(&example, &case(secret.expose(), &body, now + 600), &dir.0),
        "a delivery older than five minutes is refused"
    );
}
