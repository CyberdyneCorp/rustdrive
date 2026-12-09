#!/usr/bin/env python3
"""A stand-in for the few `kubectl` and `docker` calls of kube.sh, for test_kube.py.

    fake_kube.py STATE kubectl ARGS...
    fake_kube.py STATE docker pause|unpause NODE
    fake_kube.py STATE helm upgrade RELEASE CHART ... --set-string image.tag=TAG ...

STATE is a JSON file: `pods` (name, ip, node, uid, labels), `holder` (the pod holding
audit.writer), `replicas` (per Deployment component), `replace` (whether a deleted pod comes
back) and `log` (the mutating calls). A deleted Deployment pod is replaced by a new name, a
StatefulSet pod (no `component` label) by the same name with a new UID; a deleted holder hands
the lock to another worker. `rollout restart deployment.apps/rustdrive-<component>` replaces
every pod of the component; `rollout status` fails while `rollout_stuck` is set. `helm upgrade`
adds the migration Job's `Completed` event at `migrated_at` (none without it) and replaces every
api pod with one of the new image created at `pods_at`; `get events` lists `events`.
"""

import json
import os
import sys
import uuid
from pathlib import Path


def matches(pod, selector):
    pairs = [term.split("=", 1) for term in selector.split(",") if term]
    return all(pod["labels"].get(key) == value for key, value in pairs)


def as_item(pod):
    metadata = {"name": pod["name"], "uid": pod["uid"], "labels": pod["labels"]}
    return {
        "metadata": dict(metadata, creationTimestamp=pod.get("created", "2026-01-01T00:00:00Z")),
        "status": {
            "phase": pod.get("phase", "Running"),
            "podIP": pod["ip"],
            "conditions": [{"type": "Ready", "status": "True"}],
        },
        "spec": {"nodeName": pod["node"], "containers": [{"image": pod.get("image", "rustdrive:dev")}]},
    }


def option(args, flag):
    return args[args.index(flag) + 1] if flag in args else None


def replace(state, pod):
    if not state.get("replace", True):
        return
    clone = dict(pod, uid=str(uuid.uuid4()), ip=pod["ip"] + "1")
    if "app.kubernetes.io/component" in pod["labels"]:
        clone["name"] = pod["name"] + "-r"
    state["pods"].append(clone)


def delete(state, name):
    pod = next(p for p in state["pods"] if p["name"] == name)
    state["pods"].remove(pod)
    state["log"].append(f"delete {name}")
    replace(state, pod)
    if state.get("holder") == name:
        workers = [p["name"] for p in state["pods"] if p["labels"].get("app.kubernetes.io/component") == "worker"]
        state["holder"] = next((w for w in workers if w != name), None)


def get(state, args):
    if args[1] == "events":
        return json.dumps({"items": state.get("events", [])})
    pods = [p for p in state["pods"] if matches(p, option(args, "-l") or "")]
    output = option(args, "-o")
    if args[1] == "deploy":
        component = (option(args, "-l") or "").rsplit("=", 1)[-1]
        if output == "name":
            return f"deployment.apps/rustdrive-{component}\n" if component in state["replicas"] else ""
        return str(state["replicas"][component])
    if output == "name":
        return "".join(f"pod/{p['name']}\n" for p in pods)
    if output and output.startswith("jsonpath"):
        return next(p["uid"] for p in state["pods"] if p["name"] == args[2])
    return json.dumps({"items": [as_item(p) for p in pods]})


def holder_notice(state):
    sys.stdin.read()
    pod = next((p for p in state["pods"] if p["name"] == state.get("holder")), None)
    return f"NOTICE:  chaos-holder|{pod['ip']}|rustdrive\n" if pod else "DO\n"


def rollout(state, args):
    action, name = args[1], args[2]
    if action == "status":
        return None if state.get("rollout_stuck") else ""
    state["log"].append(f"rollout restart {name}")
    component = name.rsplit("rustdrive-", 1)[-1]
    for old in [p for p in state["pods"] if p["labels"].get("app.kubernetes.io/component") == component]:
        state["pods"].remove(old)
        replace(state, old)
    return ""


def helm(state, args):
    tag = option(args, "--set-string").split("=", 1)[1]
    state["log"].append(f"helm upgrade {args[1]} image.tag={tag}")
    if state.get("migrated_at"):
        job = {"kind": "Job", "name": f"{args[1]}-migrate"}
        state.setdefault("events", []).append(
            {"involvedObject": job, "reason": "Completed", "lastTimestamp": state["migrated_at"]}
        )
    for old in [p for p in state["pods"] if p["labels"].get("app.kubernetes.io/component") == "api"]:
        state["pods"].remove(old)
        state["pods"].append(dict(old, name=old["name"] + "-u", image=f"rustdrive:{tag}", created=state["pods_at"]))
    return ""


def kubectl(state, args):
    if args[:2] == ["-n", state.get("namespace", "rustdrive")]:
        args = args[2:]
    if args[0] == "get" and args[1] == "--raw":
        return None
    if args[0] == "get":
        return get(state, args)
    if args[0] == "delete":
        delete(state, args[2])
        return ""
    if args[0] == "exec":
        return holder_notice(state)
    if args[0] == "rollout":
        return rollout(state, args)
    raise SystemExit(f"fake kubectl: unexpected {args}")


def save(path: Path, state: dict) -> None:
    """Replaces STATE atomically: a concurrent call never reads a half-written file."""
    temporary = path.with_name(f"{path.name}.{os.getpid()}.tmp")
    temporary.write_text(json.dumps(state))
    os.replace(temporary, path)


def main():
    path = Path(sys.argv[1])
    text = path.read_text()
    state = json.loads(text)
    tool, args = sys.argv[2], sys.argv[3:]
    if tool == "docker":
        state["log"].append(" ".join(args))
        output = ""
    elif tool == "helm":
        output = helm(state, args)
    else:
        output = kubectl(state, args)
    # Only a mutating call writes, and atomically. kube.sh runs reads concurrently (the two
    # process substitutions of chaos_partition_node); a read that rewrote the file in place
    # could truncate it under the other, which then failed to parse it and listed no pods.
    if json.dumps(state) != json.dumps(json.loads(text)):
        save(path, state)
    if output is None:
        return 1
    sys.stdout.write(output)
    return 0


if __name__ == "__main__":
    sys.exit(main())
