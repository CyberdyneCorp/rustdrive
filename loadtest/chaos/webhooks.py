#!/usr/bin/env python3
"""Exactly-once webhook deliveries under chaos (task 5.3).

    webhooks.py setup --api URL --token-file F --folder ID --target URL --receiver URL
    webhooks.py check --api URL --token-file F --subscription ID --receiver URL \
                      --ledger L.jsonl [--timeout 900] --out W.json

`setup` subscribes the token's owner to `file.created` in the ledger's folder, delivering to the
receiver (`tests/events/receiver.py`, served by `receiver_pod.py`) at `--target`, the URL the
worker pods reach, and arms the receiver with the signing secret through `--receiver`, the URL
this tool reaches. It prints the subscription ID.

`check` waits until the receiver verified a delivery for every file in the ledger, then compares
three views: the ledger (what must be delivered), the receiver (what arrived, counted per
`webhook-id`) and the server's delivery log. It passes when every ledger file was delivered,
each file has one `webhook-id`, every arrival is logged as succeeded exactly once, and the
receiver refused nothing.

Delivery is at-least-once with an idempotency key (design.md D6): a worker killed after the
receiver answered but before it recorded the success sends the same `webhook-id` again, and
receivers deduplicate on it. Such repeats are reported as `redelivered` and do not fail the
check; one effect under two `webhook-id`s (`split`) or two recorded successes do.
"""

from __future__ import annotations

import argparse
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import Api, read_jsonl, read_token, send, write_json  # noqa: E402

KIND = "file.created"
POLL_S = 5.0
# A delivery the receiver answered is logged by the worker a moment later.
LOG_GRACE_S = 30.0


def subscribe(api: Api, folder: str, target: str) -> dict:
    payload = {"targetUrl": target, "filter": {"kinds": [KIND], "folderIds": [folder]}}
    answer = api.json("POST", "/v1/webhooks", payload)
    if answer.status != 201:
        raise SystemExit(f"POST /v1/webhooks answered {answer.status}: {answer.body[:300]!r}")
    return answer.json()


def arm_receiver(receiver: str, secret: str) -> None:
    answer = send("PUT", receiver.rstrip("/") + "/secret", secret.encode(), {}, 10)
    if answer.status != 204:
        raise SystemExit(f"arming the receiver answered {answer.status}")


def receiver_state(receiver: str) -> dict:
    answer = send("GET", receiver.rstrip("/") + "/deliveries", None, {}, 30)
    if answer.status != 200:
        raise SystemExit(f"the receiver answered {answer.status}")
    return answer.json()


def delivery_log(api: Api, subscription: str) -> list[dict]:
    """Every attempt in the server's delivery log, all pages."""
    entries, token = [], None
    while True:
        query = "?pageSize=100" + (f"&pageToken={token}" if token else "")
        answer = api.request("GET", f"/v1/webhooks/{subscription}/deliveries{query}")
        if answer.status != 200:
            raise SystemExit(f"the delivery log answered {answer.status}")
        page = answer.json()
        entries.extend(page["deliveries"])
        token = page.get("nextPageToken")
        if not token:
            return entries


def missing_files(expected: list[str], verified: list[dict]) -> list[str]:
    seen = {delivery.get("fileId") for delivery in verified if delivery.get("type") == KIND}
    return [file_id for file_id in expected if file_id not in seen]


def evaluate(expected: list[str], receiver: dict, log: list[dict]) -> dict:
    """The exactly-once verdict over the ledger's file IDs, the receiver and the delivery log."""
    verified = [delivery for delivery in receiver["verified"] if delivery.get("type") == KIND]
    arrivals = Counter(delivery["webhookId"] for delivery in verified)
    ids_by_file = defaultdict(set)
    for delivery in verified:
        ids_by_file[delivery.get("fileId")].add(delivery["webhookId"])
    logged = Counter(entry["webhookId"] for entry in log if entry.get("status") == "succeeded")
    result = {
        "expected": len(expected),
        "arrivals": sum(arrivals.values()),
        "missing": missing_files(expected, verified),
        "redelivered": {webhook_id: count for webhook_id, count in arrivals.items() if count > 1},
        "split": sorted(file_id for file_id, ids in ids_by_file.items() if len(ids) > 1),
        "unlogged": sorted(webhook_id for webhook_id in arrivals if logged[webhook_id] == 0),
        "logged_twice": sorted(webhook_id for webhook_id, count in logged.items() if count > 1),
        "refused": receiver.get("refused", 0),
    }
    faults = [result[key] for key in ("missing", "split", "unlogged", "logged_twice", "refused")]
    result["ok"] = bool(expected) and not any(faults)
    return result


def wait_for_deliveries(receiver: str, expected: list[str], timeout: float, clock=time.monotonic, sleep=time.sleep) -> dict:
    """The receiver's state once every expected file arrived, or at the deadline."""
    deadline = clock() + timeout
    while True:
        state = receiver_state(receiver)
        if not missing_files(expected, state["verified"]) or clock() >= deadline:
            return state
        sleep(POLL_S)


def settled_verdict(api: Api, subscription: str, expected: list[str], state: dict, clock=time.monotonic, sleep=time.sleep) -> dict:
    """The verdict once the delivery log caught up with the receiver, or after the grace."""
    deadline = clock() + LOG_GRACE_S
    while True:
        result = evaluate(expected, state, delivery_log(api, subscription))
        if not result["unlogged"] or clock() >= deadline:
            return result
        sleep(POLL_S)


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("setup", "check"):
        command = commands.add_parser(name)
        command.add_argument("--api", action="append", required=True)
        command.add_argument("--token-file", required=True)
        command.add_argument("--receiver", required=True)
    setup = commands.choices["setup"]
    setup.add_argument("--folder", required=True)
    setup.add_argument("--target", required=True)
    check = commands.choices["check"]
    check.add_argument("--subscription", required=True)
    check.add_argument("--ledger", required=True)
    check.add_argument("--timeout", type=float, default=900)
    check.add_argument("--out", default="-")
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = parse_args(argv)
    api = Api(args.api, read_token(args.token_file))
    if args.command == "setup":
        created = subscribe(api, args.folder, args.target)
        arm_receiver(args.receiver, created["secret"])
        print(created["id"])
        return 0
    expected = [entry["fileId"] for entry in read_jsonl(args.ledger)]
    state = wait_for_deliveries(args.receiver, expected, args.timeout)
    result = settled_verdict(api, args.subscription, expected, state)
    write_json(args.out, result)
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
