"""pytest plugin that lets ceph/s3-tests run against Rustdrive (tests/s3/run.sh loads it).

Rustdrive has no CreateBucket or DeleteBucket: a bucket is a drive or an admin's bucket alias of
a folder (decision C6 of D-4a.6). s3-tests creates a fresh bucket for nearly every test, so the
plugin answers the two calls of its own client through the REST API instead: CreateBucket makes
a folder in the main user's personal drive and an alias of the same name for it
(`POST /v1/admin/bucket-aliases`); DeleteBucket removes the alias and deletes the folder for good
with everything in it. Every other call reaches the S3 endpoint unchanged.

CreateBucket with an ACL other than `private`, or with a grant, fails with 501 NotImplemented,
as the S3 endpoint answers an object write asking for one: a test whose setup asks for a public
bucket must fail, not pass on a bucket that is not public. Tests that pass only because the
plugin answered CreateBucket (bucket naming rules) are excluded, not curated.

The suite's cleanup between tests lists object versions, which Rustdrive does not serve; it is
replaced by DeleteBucket alone, which takes the folder's content with it.

Environment: RUSTDRIVE_URL and RUSTDRIVE_ADMIN_TOKEN (the main user, an admin).
"""

import os

import botocore.client
import botocore.exceptions
import requests

_API = os.environ["RUSTDRIVE_URL"].rstrip("/")
_HEADERS = {"Authorization": "Bearer " + os.environ["RUSTDRIVE_ADMIN_TOKEN"]}
_TIMEOUT = 30
_real_call = botocore.client.BaseClient._make_api_call


def _api(method, path, **kwargs):
    response = requests.request(
        method, _API + path, headers=_HEADERS, timeout=_TIMEOUT, **kwargs
    )
    response.raise_for_status()
    return response.json() if response.content else None


def _personal_root():
    drives = _api("GET", "/v1/drives")["drives"]
    return next(d["rootId"] for d in drives if d["kind"] == "personal")


# Bucket name -> folder ID, for the buckets this run created (every run has a fresh tenant).
_folders = {}


def _create_bucket(name):
    folder = _api(
        "POST",
        "/v1/files",
        json={"name": name, "parentId": _personal_root(), "kind": "folder"},
    )
    _api(
        "POST",
        "/v1/admin/bucket-aliases",
        json={"name": name, "folderId": folder["id"]},
    )
    _folders[name] = folder["id"]


def _delete_bucket(name):
    _api("DELETE", "/v1/admin/bucket-aliases/" + name)
    _api("DELETE", "/v1/files/" + _folders.pop(name))


def _empty_response(status):
    return {"ResponseMetadata": {"HTTPStatusCode": status}}


def _refuse_acl(params):
    asks_for_acl = params.get("ACL", "private") != "private" or any(
        name.startswith("Grant") for name in params
    )
    if asks_for_acl:
        error = {"Code": "NotImplemented", "Message": "ACLs are not supported"}
        response = {"Error": error, "ResponseMetadata": {"HTTPStatusCode": 501}}
        raise botocore.exceptions.ClientError(response, "CreateBucket")


def _make_api_call(self, operation_name, api_params):
    if operation_name == "CreateBucket":
        _refuse_acl(api_params)
        _create_bucket(api_params["Bucket"])
        return _empty_response(200)
    if operation_name == "DeleteBucket":
        _delete_bucket(api_params["Bucket"])
        return _empty_response(204)
    return _real_call(self, operation_name, api_params)


def _nuke_bucket(client, bucket):
    client.delete_bucket(Bucket=bucket)


def pytest_configure(config):
    botocore.client.BaseClient._make_api_call = _make_api_call
    import s3tests.functional as functional  # noqa: PLC0415 (after the patch, on purpose)

    functional.nuke_bucket = _nuke_bucket
