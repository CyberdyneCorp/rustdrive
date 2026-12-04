"""Pyloros ReBAC calls the scripts need: a service token, and reading and installing a model.

The endpoints are those of Pyloros' openapi/rebac.yaml at the pinned tag. Standard library only.
"""

from __future__ import annotations

import base64
import hashlib
import json
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

from pyloros_cli import SetupError

MODEL_FILE = Path(__file__).resolve().parent / "rebac-model.json"
MODEL_PATH = "/api/v1/clients/me/rebac/model"


@dataclass
class Response:
    status: int
    body: object


def request(method: str, url: str, token: str | None = None, body: object = None) -> Response:
    """Sends JSON and returns the status with the decoded body (text when it is not JSON)."""
    headers = {"accept": "application/json"}
    data = None
    if token:
        headers["authorization"] = f"Bearer {token}"
    if body is not None:
        data = json.dumps(body).encode()
        headers["content-type"] = "application/json"
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return Response(resp.status, _decode(resp.read()))
    except urllib.error.HTTPError as err:
        return Response(err.code, _decode(err.read()))
    except urllib.error.URLError as err:
        raise SetupError(f"{method} {url}: {err.reason}") from None


def _decode(raw: bytes) -> object:
    text = raw.decode(errors="replace")
    try:
        return json.loads(text) if text else None
    except json.JSONDecodeError:
        return text


def service_token(base_url: str, client_id: str, secret: str, scopes: str) -> str:
    """A client-credentials token for the service client, limited to `scopes`."""
    basic = base64.b64encode(f"{client_id}:{secret}".encode()).decode()
    form = urllib.parse.urlencode({"grant_type": "client_credentials", "scope": scopes}).encode()
    req = urllib.request.Request(
        f"{base_url}/api/v1/auth/oauth2/token",
        data=form,
        headers={"authorization": f"Basic {basic}", "content-type": "application/x-www-form-urlencoded"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return json.load(resp)["access_token"]
    except urllib.error.HTTPError as err:
        detail = err.read().decode(errors="replace")[:300]
        raise SetupError(f"service token for {client_id} refused ({err.code}): {detail}") from None
    except OSError as err:  # URLError (refused, DNS), a reset or a timeout
        raise SetupError(f"service token for {client_id}: {base_url}: {getattr(err, 'reason', err)}") from None
    except (KeyError, TypeError, json.JSONDecodeError):
        raise SetupError(f"service token for {client_id}: the token endpoint returned no access_token") from None


def load_model(path: Path = MODEL_FILE) -> dict:
    return json.loads(path.read_text())


def canonical(model: dict) -> dict:
    """The model as Pyloros stores it: relation targets are a sorted set, everything else as is.

    Pyloros keeps relation destinations in a set and the model in jsonb (keys unordered), so
    two documents are the same model exactly when their canonical forms are equal.
    """
    types = {}
    for kind, definition in model.get("types", {}).items():
        relations = {name: sorted(set(targets)) for name, targets in definition.get("relations", {}).items()}
        types[kind] = {**definition, "relations": relations}
    return {**model, "types": types}


def digest(model: dict) -> str:
    text = json.dumps(canonical(model), sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(text.encode()).hexdigest()


def installed_model(base_url: str, token: str) -> dict | None:
    """The client's installed model, or None when it has none."""
    resp = request("GET", base_url + MODEL_PATH, token)
    if resp.status == 404:
        return None
    if resp.status != 200 or not isinstance(resp.body, dict):
        raise SetupError(f"reading the ReBAC model failed ({resp.status}): {resp.body}")
    return resp.body


def install_model(base_url: str, token: str, model: dict) -> Response:
    """PUTs the model; the caller decides what a non-204 status means."""
    return request("PUT", base_url + MODEL_PATH, token, model)
