# s3-tests excluded from the curated subset

Every test in `s3tests/functional/test_s3.py` of ceph/s3-tests, at the commit pinned in
`.github/workflows/compat.yml`, is either in `s3-tests.txt` (run in CI, must pass) or below with
the reason it is not. The list comes from a run of the whole file against Rustdrive (838 test
IDs: 153 curated, 685 excluded). Decisions C9 and C10 are in
`openspec/changes/archive/2026-12-09-phase-4a-s3-webdav/design.md`.

When Rustdrive gains a feature, run its tests (`S3TESTS_LIST` names a file of test IDs, see
`tests/s3/run.sh`) and move the ones that pass to `s3-tests.txt`.

## Bucket logging (39)

Bucket logging (a Ceph extension; the suite skips most of these itself). Rustdrive keeps its own audit log (phase 1), not S3 server-access logs.

- `test_put_bucket_logging`
- `test_bucket_logging_mtime`
- `test_bucket_logging_simple_key`
- `test_bucket_logging_partitioned_key`
- `test_bucket_logging_bucket_auth_type`
- `test_bucket_logging_request_id`
- `test_bucket_logging_requester_assumed_role`
- `test_bucket_logging_bucket_acl_required`
- `test_bucket_logging_object_acl_required`
- `test_put_bucket_logging_errors`
- `test_bucket_logging_owner`
- `test_put_bucket_logging_permissions`
- `test_put_bucket_logging_policy_wildcard`
- `test_put_bucket_logging_policy_wildcard_objects`
- `test_bucket_logging_permission_change_s`
- `test_put_bucket_logging_tenant_s`
- `test_put_bucket_logging_account_s`
- `test_rm_bucket_logging`
- `test_bucket_logging_put_objects`
- `test_bucket_logging_put_objects_versioned`
- `test_bucket_logging_put_concurrency`
- `test_bucket_logging_delete_objects`
- `test_bucket_logging_delete_objects_versioned`
- `test_bucket_logging_get_objects`
- `test_bucket_logging_get_objects_versioned`
- `test_bucket_logging_copy_objects`
- `test_bucket_logging_copy_objects_versioned`
- `test_bucket_logging_copy_objects_bucket`
- `test_bucket_logging_copy_objects_bucket_versioned`
- `test_bucket_logging_head_objects`
- `test_bucket_logging_head_objects_versioned`
- `test_bucket_logging_mpu_s`
- `test_bucket_logging_mpu_versioned_s`
- `test_bucket_logging_mpu_copy`
- `test_bucket_logging_mpu_copy_versioned`
- `test_bucket_logging_multi_delete`
- `test_bucket_logging_multi_delete_versioned`
- `test_bucket_logging_multiple_prefixes`
- `test_bucket_logging_single_prefix`

## Server-side encryption (137)

Server-side encryption headers (SSE-S3, SSE-KMS, SSE-C) and bucket encryption configuration are not supported: every blob is already encrypted at rest with the tenant's envelope key (phase 1), and the S3 gateway ignores or refuses the SSE headers. Tests that pass only because the headers are ignored are excluded too, so the list claims no SSE conformance.

- `test_multipart_sse_c_get_part`
- `test_non_multipart_sse_c_get_part`
- `test_encrypted_transfer_1b`
- `test_encrypted_transfer_1kb`
- `test_encrypted_transfer_1MB`
- `test_encrypted_transfer_13b`
- `test_encryption_sse_c_method_head`
- `test_encryption_sse_c_present`
- `test_encryption_sse_c_other_key`
- `test_encryption_sse_c_invalid_md5`
- `test_encryption_sse_c_no_md5`
- `test_encryption_sse_c_no_key`
- `test_encryption_key_no_sse_c`
- `test_encryption_sse_c_multipart_upload`
- `test_encryption_sse_c_unaligned_multipart_upload`
- `test_encryption_sse_c_multipart_invalid_chunks_1`
- `test_encryption_sse_c_multipart_invalid_chunks_2`
- `test_encryption_sse_c_multipart_bad_download`
- `test_encryption_sse_c_post_object_authenticated_request`
- `test_encryption_sse_c_enforced_with_bucket_policy`
- `test_encryption_sse_c_deny_algo_with_bucket_policy`
- `test_sse_kms_method_head`
- `test_sse_kms_present`
- `test_sse_kms_no_key`
- `test_sse_kms_not_declared`
- `test_sse_kms_multipart_upload`
- `test_sse_kms_multipart_invalid_chunks_1`
- `test_sse_kms_multipart_invalid_chunks_2`
- `test_sse_kms_post_object_authenticated_request`
- `test_sse_kms_transfer_1b`
- `test_sse_kms_transfer_1kb`
- `test_sse_kms_transfer_1MB`
- `test_sse_kms_transfer_13b`
- `test_sse_kms_read_declare`
- `test_put_obj_enc_conflict_c_s3`
- `test_put_obj_enc_conflict_c_kms`
- `test_put_obj_enc_conflict_s3_kms`
- `test_put_obj_enc_conflict_bad_enc_kms`
- `test_bucket_policy_put_obj_s3_incorrect_algo_sse_s3`
- `test_put_bucket_encryption_s3`
- `test_put_bucket_encryption_kms`
- `test_get_bucket_encryption_s3`
- `test_get_bucket_encryption_kms`
- `test_delete_bucket_encryption_s3`
- `test_delete_bucket_encryption_kms`
- `test_sse_s3_default_upload_1b`
- `test_sse_s3_default_upload_1kb`
- `test_sse_s3_default_upload_1mb`
- `test_sse_s3_default_upload_8mb`
- `test_sse_kms_default_upload_1b`
- `test_sse_kms_default_upload_1kb`
- `test_sse_kms_default_upload_1mb`
- `test_sse_kms_default_upload_8mb`
- `test_sse_s3_default_method_head`
- `test_sse_s3_default_multipart_upload`
- `test_sse_s3_default_post_object_authenticated_request`
- `test_sse_kms_default_post_object_authenticated_request`
- `test_sse_s3_encrypted_upload_1b`
- `test_sse_s3_encrypted_upload_1kb`
- `test_sse_s3_encrypted_upload_1mb`
- `test_sse_s3_encrypted_upload_8mb`
- `test_get_sse_c_encrypted_object_attributes`
- `test_copy_part_enc[unencrypted-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[unencrypted-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[unencrypted-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-s3-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-s3-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-s3-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-s3-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-c-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-c-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-c-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-c-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-kms-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-kms-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-kms-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_part_enc[sse-kms-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_enc[unencrypted-sse-s3-STANDARD-STANDARD-1]`
- `test_copy_enc[unencrypted-sse-s3-STANDARD-STANDARD-1024]`
- `test_copy_enc[unencrypted-sse-s3-STANDARD-STANDARD-1048576]`
- `test_copy_enc[unencrypted-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_enc[unencrypted-sse-c-STANDARD-STANDARD-1]`
- `test_copy_enc[unencrypted-sse-c-STANDARD-STANDARD-1024]`
- `test_copy_enc[unencrypted-sse-c-STANDARD-STANDARD-1048576]`
- `test_copy_enc[unencrypted-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_enc[unencrypted-sse-kms-STANDARD-STANDARD-1]`
- `test_copy_enc[unencrypted-sse-kms-STANDARD-STANDARD-1024]`
- `test_copy_enc[unencrypted-sse-kms-STANDARD-STANDARD-1048576]`
- `test_copy_enc[unencrypted-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-s3-unencrypted-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-s3-unencrypted-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-s3-unencrypted-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-s3-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-s3-sse-s3-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-s3-sse-s3-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-s3-sse-s3-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-s3-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-s3-sse-c-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-s3-sse-c-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-s3-sse-c-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-s3-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-s3-sse-kms-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-s3-sse-kms-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-s3-sse-kms-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-s3-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-c-unencrypted-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-c-unencrypted-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-c-unencrypted-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-c-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-c-sse-s3-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-c-sse-s3-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-c-sse-s3-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-c-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-c-sse-c-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-c-sse-c-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-c-sse-c-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-c-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-c-sse-kms-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-c-sse-kms-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-c-sse-kms-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-c-sse-kms-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-kms-unencrypted-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-kms-unencrypted-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-kms-unencrypted-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-kms-unencrypted-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-kms-sse-s3-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-kms-sse-s3-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-kms-sse-s3-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-kms-sse-s3-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-kms-sse-c-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-kms-sse-c-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-kms-sse-c-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-kms-sse-c-STANDARD-STANDARD-8388608]`
- `test_copy_enc[sse-kms-sse-kms-STANDARD-STANDARD-1]`
- `test_copy_enc[sse-kms-sse-kms-STANDARD-STANDARD-1024]`
- `test_copy_enc[sse-kms-sse-kms-STANDARD-STANDARD-1048576]`
- `test_copy_enc[sse-kms-sse-kms-STANDARD-STANDARD-8388608]`

## POST Object (36)

POST Object (browser form uploads with a signed policy) is not supported (phase-4a design, out of scope).

- `test_post_object_anonymous_request`
- `test_post_object_authenticated_request`
- `test_post_object_authenticated_no_content_type`
- `test_post_object_authenticated_request_bad_access_key`
- `test_post_object_set_success_code`
- `test_post_object_set_invalid_success_code`
- `test_post_object_upload_larger_than_chunk`
- `test_post_object_set_key_from_filename`
- `test_post_object_ignored_header`
- `test_post_object_case_insensitive_condition_fields`
- `test_post_object_escaped_field_values`
- `test_post_object_success_redirect_action`
- `test_post_object_invalid_signature`
- `test_post_object_invalid_access_key`
- `test_post_object_invalid_date_format`
- `test_post_object_no_key_specified`
- `test_post_object_missing_signature`
- `test_post_object_missing_policy_condition`
- `test_post_object_user_specified_header`
- `test_post_object_request_missing_policy_specified_field`
- `test_post_object_condition_is_case_sensitive`
- `test_post_object_expires_is_case_sensitive`
- `test_post_object_expired_policy`
- `test_post_object_wrong_bucket`
- `test_post_object_invalid_request_field_value`
- `test_post_object_missing_expires_condition`
- `test_post_object_missing_conditions_list`
- `test_post_object_upload_size_limit_exceeded`
- `test_post_object_missing_content_length_argument`
- `test_post_object_invalid_content_length_argument`
- `test_post_object_upload_size_below_minimum`
- `test_post_object_upload_size_rgw_chunk_size_bug`
- `test_post_object_empty_conditions`
- `test_post_object_tags_anonymous_request`
- `test_post_object_tags_authenticated_request`
- `test_post_object_upload_checksum`

## Object Lock (39)

Object Lock (retention, legal hold) is not supported; retention, legal hold and WORM are on the roadmap backlog as Rustdrive policies, not S3 object settings.

- `test_object_lock_put_obj_lock`
- `test_object_lock_put_obj_lock_invalid_bucket`
- `test_object_lock_put_obj_lock_enable_after_create`
- `test_object_lock_put_obj_lock_with_days_and_years`
- `test_object_lock_put_obj_lock_invalid_days`
- `test_object_lock_put_obj_lock_invalid_years`
- `test_object_lock_put_obj_lock_invalid_mode`
- `test_object_lock_put_obj_lock_invalid_status`
- `test_object_lock_suspend_versioning`
- `test_object_lock_get_obj_lock`
- `test_object_lock_get_obj_lock_invalid_bucket`
- `test_object_lock_put_obj_retention`
- `test_object_lock_put_obj_retention_invalid_bucket`
- `test_object_lock_put_obj_retention_invalid_mode`
- `test_object_lock_get_obj_retention`
- `test_object_lock_get_obj_retention_iso8601`
- `test_object_lock_get_obj_retention_invalid_bucket`
- `test_object_lock_put_obj_retention_versionid`
- `test_object_lock_put_obj_retention_override_default_retention`
- `test_object_lock_put_obj_retention_increase_period`
- `test_object_lock_put_obj_retention_shorten_period`
- `test_object_lock_put_obj_retention_shorten_period_bypass`
- `test_object_lock_delete_object_with_retention`
- `test_object_lock_delete_multipart_object_with_retention`
- `test_object_lock_delete_object_with_retention_and_marker`
- `test_object_lock_multi_delete_object_with_retention`
- `test_object_lock_put_legal_hold`
- `test_object_lock_put_legal_hold_invalid_bucket`
- `test_object_lock_put_legal_hold_invalid_status`
- `test_object_lock_get_legal_hold`
- `test_object_lock_get_legal_hold_invalid_bucket`
- `test_object_lock_delete_object_with_legal_hold_on`
- `test_object_lock_delete_multipart_object_with_legal_hold_on`
- `test_object_lock_delete_object_with_legal_hold_off`
- `test_object_lock_get_obj_metadata`
- `test_object_lock_uploading_obj`
- `test_object_lock_changing_mode_from_governance_with_bypass`
- `test_object_lock_changing_mode_from_governance_without_bypass`
- `test_object_lock_changing_mode_from_compliance`

## Bucket versioning (61)

S3 bucket versioning (PutBucketVersioning, version IDs, delete markers) is not exposed: Rustdrive keeps file versions natively (REST and web), and the S3 view is always the current version (phase-4a design).

- `test_bucket_list_return_data_versioning`
- `test_versioning_concurrent_multi_object_delete`
- `test_object_put_acl_mtime`
- `test_object_copy_versioned_bucket`
- `test_object_copy_versioned_url_encoding`
- `test_object_copy_versioning_multipart_upload`
- `test_multipart_copy_versioned`
- `test_versioning_bucket_create_suspend`
- `test_versioning_obj_create_read_remove`
- `test_versioning_obj_create_read_remove_head`
- `test_versioning_stack_delete_merkers`
- `test_versioning_obj_plain_null_version_removal`
- `test_versioning_obj_plain_null_version_overwrite`
- `test_versioning_obj_plain_null_version_overwrite_suspended`
- `test_versioning_obj_suspend_versions`
- `test_versioning_obj_suspended_copy`
- `test_versioning_obj_create_versions_remove_all`
- `test_versioning_obj_create_versions_remove_special_names`
- `test_versioning_obj_create_overwrite_multipart`
- `test_versioning_obj_list_marker`
- `test_versioning_copy_obj_version`
- `test_versioning_multi_object_delete`
- `test_versioning_multi_object_delete_with_marker`
- `test_versioning_multi_object_delete_with_marker_create`
- `test_versioned_object_acl`
- `test_versioned_object_acl_no_version_specified`
- `test_versioned_concurrent_object_create_concurrent_remove`
- `test_versioned_concurrent_object_create_and_remove`
- `test_lifecycle_expiration_versioning_enabled`
- `test_lifecycle_expiration_versioned_tags2`
- `test_lifecycle_expiration_noncur_tags1`
- `test_lifecycle_expiration_newer_noncurrent`
- `test_lifecycle_expiration_size_gt`
- `test_lifecycle_expiration_size_lt`
- `test_lifecycle_noncur_expiration`
- `test_lifecycle_deletemarker_expiration`
- `test_lifecycle_deletemarker_expiration_with_days_tag`
- `test_versioning_bucket_atomic_upload_return_version_id`
- `test_versioning_bucket_multipart_upload_return_version_id`
- `test_get_versioned_object_attributes`
- `test_delete_marker_nonversioned`
- `test_delete_marker_versioned`
- `test_delete_marker_suspended`
- `test_delete_marker_expiration`
- `test_put_current_object_if_none_match`
- `test_multipart_put_current_object_if_none_match`
- `test_put_current_object_if_match`
- `test_multipart_put_current_object_if_match`
- `test_put_object_current_if_match`
- `test_delete_object_current_if_match`
- `test_delete_object_version_if_match`
- `test_delete_object_current_if_match_last_modified_time`
- `test_delete_object_version_if_match_last_modified_time`
- `test_delete_object_current_if_match_size`
- `test_delete_object_version_if_match_size`
- `test_delete_objects_current_if_match`
- `test_delete_objects_version_if_match`
- `test_delete_objects_current_if_match_last_modified_time`
- `test_delete_objects_version_if_match_last_modified_time`
- `test_delete_objects_current_if_match_size`
- `test_delete_objects_version_if_match_size`

## Lifecycle (26)

Lifecycle configuration is not supported; retention policies and storage tiers are on the roadmap backlog as Rustdrive folder policies.

- `test_lifecycle_set`
- `test_lifecycle_get`
- `test_lifecycle_delete`
- `test_lifecycle_get_no_id`
- `test_lifecycle_expiration`
- `test_lifecyclev2_expiration`
- `test_lifecycle_expiration_tags1`
- `test_lifecycle_expiration_tags2`
- `test_lifecycle_id_too_long`
- `test_lifecycle_same_id`
- `test_lifecycle_invalid_status`
- `test_lifecycle_set_date`
- `test_lifecycle_set_invalid_date`
- `test_lifecycle_expiration_date`
- `test_lifecycle_expiration_days0`
- `test_lifecycle_expiration_header_put`
- `test_lifecycle_expiration_header_head`
- `test_lifecycle_expiration_header_tags_head`
- `test_lifecycle_expiration_header_and_tags_head`
- `test_lifecycle_set_noncurrent`
- `test_lifecycle_set_deletemarker`
- `test_lifecycle_set_filter`
- `test_lifecycle_set_empty_filter`
- `test_lifecycle_set_multipart`
- `test_lifecycle_multipart_expiration`
- `test_lifecycle_transition_set_invalid_date`

## CORS (14)

CORS configuration (PutBucketCors) and CORS preflight on the S3 endpoint are not supported; browsers use the REST API.

- `test_set_cors`
- `test_cors_origin_response`
- `test_cors_origin_wildcard`
- `test_cors_header_option`
- `test_cors_presigned_get_object`
- `test_cors_presigned_get_object_tenant`
- `test_cors_presigned_get_object_v2`
- `test_cors_presigned_get_object_tenant_v2`
- `test_cors_presigned_put_object`
- `test_cors_presigned_put_object_with_acl`
- `test_cors_presigned_put_object_v2`
- `test_cors_presigned_put_object_tenant_v2`
- `test_cors_presigned_put_object_tenant`
- `test_cors_presigned_put_object_tenant_with_acl`

## Bucket policies (40)

Bucket policies are not supported: access is decided by Rustdrive's authorization (drive and folder grants, access-key scope), never by an S3 policy document.

- `test_bucket_policy`
- `test_bucketv2_policy`
- `test_bucket_policy_acl`
- `test_bucketv2_policy_acl`
- `test_bucket_policy_different_tenant`
- `test_bucket_policy_multipart`
- `test_bucket_policy_tenanted_bucket`
- `test_bucket_policy_another_bucket`
- `test_bucketv2_policy_another_bucket`
- `test_bucket_policy_set_condition_operator_end_with_IfExists`
- `test_set_get_del_bucket_policy`
- `test_get_tags_acl_public`
- `test_put_tags_acl_public`
- `test_delete_tags_obj_public`
- `test_bucket_policy_get_obj_existing_tag`
- `test_bucket_policy_get_obj_tagging_existing_tag`
- `test_bucket_policy_put_obj_tagging_existing_tag`
- `test_bucket_policy_upload_part_copy`
- `test_bucket_policy_put_obj_copy_source`
- `test_bucket_policy_put_obj_copy_source_meta`
- `test_bucket_policy_put_obj_acl`
- `test_bucket_policy_put_obj_grant`
- `test_bucket_policy_put_obj_s3_noenc`
- `test_bucket_policy_put_obj_s3_kms`
- `test_bucket_policy_put_obj_kms_noenc`
- `test_bucket_policy_put_obj_kms_s3`
- `test_bucket_policy_put_obj_request_obj_tag`
- `test_bucket_policy_get_obj_acl_existing_tag`
- `test_get_bucket_policy_status`
- `test_get_public_acl_bucket_policy_status`
- `test_get_authpublic_acl_bucket_policy_status`
- `test_get_publicpolicy_acl_bucket_policy_status`
- `test_get_nonpublicpolicy_acl_bucket_policy_status`
- `test_get_nonpublicpolicy_principal_bucket_policy_status`
- `test_bucket_policy_allow_notprincipal`
- `test_get_public_block_deny_bucket_policy`
- `test_block_public_policy`
- `test_block_public_policy_with_principal`
- `test_multipart_upload_on_a_bucket_with_policy`
- `test_head_object_404_with_policy_prefix`

## ACLs and public access (80)

ACLs, canned ACLs, public-access blocks and ownership controls are not supported: access comes from Rustdrive grants. PutObject, CopyObject and CreateMultipartUpload accept the canned ACL `private` as a no-op and answer any other canned ACL or `x-amz-grant-*` header with 501 NotImplemented; the runner's CreateBucket does the same. Tests that set a non-private ACL as setup (`_setup_bucket_object_acl('public-read', ...)`) fail for that reason.

- `test_object_raw_get_object_acl`
- `test_object_raw_authenticated`
- `test_object_raw_authenticated_bucket_acl`
- `test_object_raw_authenticated_object_acl`
- `test_object_raw_authenticated_bucket_gone`
- `test_object_raw_authenticated_object_gone`
- `test_object_raw_get_x_amz_expires_out_range_zero`
- `test_bucket_list_return_data`
- `test_bucket_list_objects_anonymous`
- `test_bucket_listv2_objects_anonymous`
- `test_bucket_concurrent_set_canned_acl`
- `test_expected_bucket_owner`
- `test_object_raw_get_bucket_acl`
- `test_object_anon_put_write_access`
- `test_object_presigned_put_object_with_acl_tenant`
- `test_bucket_recreate_overwrite_acl`
- `test_bucket_recreate_new_acl`
- `test_bucket_acl_default`
- `test_bucket_acl_canned_during_create`
- `test_bucket_acl_canned`
- `test_bucket_acl_canned_publicreadwrite`
- `test_bucket_acl_canned_authenticatedread`
- `test_put_bucket_acl_grant_group_read`
- `test_object_acl_default`
- `test_object_acl_canned_during_create`
- `test_object_acl_canned`
- `test_object_acl_canned_publicreadwrite`
- `test_object_acl_canned_authenticatedread`
- `test_object_acl_canned_bucketownerread`
- `test_object_acl_canned_bucketownerfullcontrol`
- `test_object_acl_full_control_verify_owner`
- `test_object_acl_full_control_verify_attributes`
- `test_bucket_acl_canned_private_to_private`
- `test_object_acl`
- `test_object_acl_write`
- `test_object_acl_writeacp`
- `test_object_acl_read`
- `test_object_acl_readacp`
- `test_bucket_acl_grant_userid_fullcontrol`
- `test_bucket_acl_grant_userid_read`
- `test_bucket_acl_grant_userid_readacp`
- `test_bucket_acl_grant_userid_write`
- `test_bucket_acl_grant_userid_writeacp`
- `test_bucket_acl_grant_nonexist_user`
- `test_object_header_acl_grants`
- `test_bucket_header_acl_grants`
- `test_bucket_acl_grant_email`
- `test_bucket_acl_grant_email_not_exist`
- `test_bucket_acl_revoke_all`
- `test_access_bucket_private_object_private`
- `test_access_bucket_private_objectv2_private`
- `test_access_bucket_private_object_publicread`
- `test_access_bucket_private_objectv2_publicread`
- `test_access_bucket_private_object_publicreadwrite`
- `test_access_bucket_private_objectv2_publicreadwrite`
- `test_access_bucket_publicread_object_private`
- `test_access_bucket_publicread_object_publicread`
- `test_access_bucket_publicread_object_publicreadwrite`
- `test_access_bucket_publicreadwrite_object_private`
- `test_access_bucket_publicreadwrite_object_publicread`
- `test_access_bucket_publicreadwrite_object_publicreadwrite`
- `test_object_copy_not_owned_object_bucket`
- `test_object_copy_canned_acl`
- `test_list_multipart_upload_owner`
- `test_100_continue`
- `test_get_undefined_public_block`
- `test_put_public_block`
- `test_block_public_put_bucket_acls`
- `test_block_public_object_canned_acls`
- `test_block_public_restrict_public_buckets`
- `test_ignore_public_acls`
- `test_put_get_delete_public_block`
- `test_create_bucket_no_ownership_controls`
- `test_create_bucket_bucket_owner_enforced`
- `test_create_bucket_bucket_owner_preferred`
- `test_create_bucket_object_writer`
- `test_put_bucket_ownership_bucket_owner_enforced`
- `test_put_bucket_ownership_bucket_owner_preferred`
- `test_put_bucket_ownership_object_writer`
- `test_bucket_create_delete_bucket_ownership`

## Anonymous access (5)

Anonymous requests are refused with 403 before the bucket is looked up: Rustdrive has no public buckets (share links are the public surface), so a test that expects an anonymous 404 or 200 cannot pass.

- `test_object_raw_get`
- `test_object_raw_get_bucket_gone`
- `test_object_delete_key_bucket_gone`
- `test_object_raw_get_object_gone`
- `test_list_buckets_anonymous`

## Presigned-URL status codes (4)

Presigned-URL status codes: s3s, the S3 protocol library, refuses an expired or out-of-range presigned request with 400 where the test expects 403 (the request is refused either way), and OPTIONS on an object without an Origin header is refused with 403 where RGW answers 400 (no CORS).

- `test_object_raw_get_x_amz_expires_not_expired`
- `test_object_raw_get_x_amz_expires_out_max_range`
- `test_object_raw_get_x_amz_expires_out_positive_range`
- `test_object_raw_put_authenticated_expired`

## Additional checksums (11)

Additional checksums (x-amz-checksum-*, ChecksumAlgorithm) are not stored or returned; integrity is checked with Content-MD5 and the content hash Rustdrive stores.

- `test_object_checksum_sha256`
- `test_object_checksum_crc64nvme`
- `test_multipart_checksum_sha256`
- `test_multipart_reupload_checksum_and_etag`
- `test_multipart_use_cksum_helper_sha256`
- `test_multipart_use_cksum_helper_crc64nvme`
- `test_multipart_use_cksum_helper_crc32`
- `test_multipart_use_cksum_helper_crc32c`
- `test_multipart_use_cksum_helper_sha1`
- `test_get_multipart_checksum_object_attributes`
- `test_get_checksum_object_attributes`

## Object attributes and part reads (8)

GetObjectAttributes, GetObject with partNumber and ?torrent are not supported: a completed multipart upload is stored as one version with no part layout (decision C9).

- `test_multipart_get_part`
- `test_multipart_single_get_part`
- `test_non_multipart_get_part`
- `test_get_object_torrent`
- `test_get_multipart_object_attributes`
- `test_get_paginated_multipart_object_attributes`
- `test_get_single_multipart_object_attributes`
- `test_get_object_attributes`

## Conditional writes (17)

Conditional writes (If-Match / If-None-Match on PUT, DELETE, DeleteObjects and CompleteMultipartUpload, x-amz-copy-source-if-*) are not supported; conditional reads are (test_get_object_if*).

- `test_put_object_ifmatch_failed`
- `test_put_object_ifmatch_nonexisted_failed`
- `test_put_object_ifnonmatch_failed`
- `test_put_object_ifnonmatch_overwrite_existed_failed`
- `test_atomic_dual_conditional_write_1mb`
- `test_copy_object_ifmatch_good`
- `test_copy_object_ifmatch_failed`
- `test_copy_object_ifnonematch_good`
- `test_copy_object_ifnonematch_failed`
- `test_put_object_if_match`
- `test_multipart_put_object_if_match`
- `test_delete_object_if_match`
- `test_delete_object_if_match_last_modified_time`
- `test_delete_object_if_match_size`
- `test_delete_objects_if_match`
- `test_delete_objects_if_match_last_modified_time`
- `test_delete_objects_if_match_size`

## ETag is not MD5 (C10) (1)

The ETag is not the MD5 of the content: it identifies the stored version (decision C10), so a test that compares it with an MD5 fails. Clients must not treat it as an MD5.

- `test_object_write_check_etag`

## Multipart replays (C9, C10) (4)

Multipart replays: a second CompleteMultipartUpload after success finds no upload (the record is gone once the version is written, decision C9), and a part uploaded again gets a new ETag that names the stored part (C10), so completing with the first ETag is refused.

- `test_multipart_upload_small`
- `test_multipart_upload`
- `test_multipart_upload_resend_part`
- `test_multipart_resend_first_finishes_last`

## Object names (6)

Object names: keys are file paths, so a key with leading or trailing whitespace, control characters, an empty segment or a trailing `/` with content is refused (InvalidArgument), and a key cannot be both a file and a prefix.

- `test_bucket_listv2_delimiter_prefix_ends_with_delimiter`
- `test_bucket_list_delimiter_prefix_ends_with_delimiter`
- `test_bucket_list_delimiter_not_skip_special`
- `test_bucket_create_special_key_names`
- `test_multipart_copy_special_names`
- `test_object_read_unreadable`

## 404 instead of 403 (1)

A bucket or object the caller cannot read answers 404, not 403, so its existence does not leak (Rustdrive's authorization rule for every surface).

- `test_object_copy_not_owned_bucket`

## Bucket management (32)

Bucket management: a bucket is a drive or an admin-made bucket alias, so CreateBucket, DeleteBucket, bucket naming rules, GetBucketLocation, bucket tagging, ListBuckets pagination, ExpectedBucketOwner, RGW tenants (tenant:bucket names) and RGW usage headers are not S3 operations here. The runner backs CreateBucket and DeleteBucket with the REST API (s3tests_rustdrive.py), which follows Rustdrive's alias rules, not S3's. The `naming_good` and `dns_long` tests would pass, but only because the runner answers their one call, CreateBucket, without reaching the S3 endpoint, so they prove nothing about it.

- `test_bucket_create_naming_good_long_60`
- `test_bucket_create_naming_good_long_61`
- `test_bucket_create_naming_good_long_62`
- `test_bucket_create_naming_good_long_63`
- `test_bucket_create_naming_dns_long`
- `test_bucket_create_naming_good_starts_alpha`
- `test_bucket_create_naming_good_starts_digit`
- `test_bucket_create_naming_good_contains_hyphen`
- `test_account_usage`
- `test_head_bucket_usage`
- `test_bucket_delete_notexist`
- `test_bucket_delete_nonempty`
- `test_bucket_create_delete`
- `test_bucket_head_extended`
- `test_object_raw_get_x_amz_expires_not_expired_tenant`
- `test_bucket_create_naming_bad_starts_nonalpha`
- `test_bucket_create_naming_bad_short_one`
- `test_bucket_create_naming_bad_short_two`
- `test_bucket_create_naming_bad_ip`
- `test_bucket_create_naming_dns_underscore`
- `test_bucket_create_naming_dns_dash_at_end`
- `test_bucket_create_naming_dns_dot_dot`
- `test_bucket_create_naming_dns_dot_dash`
- `test_bucket_create_naming_dns_dash_dot`
- `test_bucket_create_exists`
- `test_bucket_get_location`
- `test_bucket_create_exists_nonowner`
- `test_list_buckets_paginated`
- `test_bucket_create_naming_good_contains_period`
- `test_bucket_recreate_not_overriding`
- `test_set_bucket_tagging`
- `test_atomic_write_bucket_gone`

## Listing extensions (23)

Listings: only `/` is a delimiter (keys are paths); unordered listing (allow-unordered) is an RGW extension; listings carry no Owner (fetch-owner) or ACL data.

- `test_bucket_list_delimiter_basic`
- `test_bucket_listv2_delimiter_basic`
- `test_bucket_list_delimiter_alt`
- `test_bucket_listv2_delimiter_alt`
- `test_bucket_list_delimiter_percentage`
- `test_bucket_listv2_delimiter_percentage`
- `test_bucket_list_delimiter_whitespace`
- `test_bucket_listv2_delimiter_whitespace`
- `test_bucket_list_delimiter_dot`
- `test_bucket_listv2_delimiter_dot`
- `test_bucket_list_delimiter_unreadable`
- `test_bucket_listv2_delimiter_unreadable`
- `test_bucket_listv2_fetchowner_notempty`
- `test_bucket_list_prefix_delimiter_alt`
- `test_bucket_listv2_prefix_delimiter_alt`
- `test_bucket_list_prefix_delimiter_prefix_not_exist`
- `test_bucket_listv2_prefix_delimiter_prefix_not_exist`
- `test_bucket_list_prefix_delimiter_delimiter_not_exist`
- `test_bucket_listv2_prefix_delimiter_delimiter_not_exist`
- `test_bucket_list_prefix_delimiter_prefix_delimiter_not_exist`
- `test_bucket_listv2_prefix_delimiter_prefix_delimiter_not_exist`
- `test_bucket_list_unordered`
- `test_bucket_listv2_unordered`

## Stored headers and wire details (7)

Stored headers and wire details: Cache-Control, Expires and Content-Encoding are not stored; non-ASCII metadata is returned RFC 2047-encoded as AWS does; x-amz-tagging-count is not returned; PUT needs Content-Length or aws-chunked (no plain chunked transfer encoding); error bodies carry no RequestId.

- `test_object_write_with_chunked_transfer_encoding`
- `test_object_requestid_matches_header_on_error`
- `test_object_write_cache_control`
- `test_object_write_expires`
- `test_object_set_get_unicode_metadata`
- `test_object_content_encoding_aws_chunked`
- `test_get_obj_head_tagging`

## Skipped by s3-tests itself (94)

s3-tests skips these against any server without the named configuration (Ceph extensions, cloud storage classes, IAM accounts); they never run.

- [iam root] user does not belong to an account:
  - `test_bucket_policy_deny_self_denied_policy`
  - `test_bucket_policy_deny_self_denied_policy_confirm_header`
- [s3 cloud] section missing cloud_storage_class:
  - `test_lifecycle_cloud_multiple_transition`
  - `test_lifecycle_noncur_cloud_transition`
  - `test_lifecycle_cloud_transition_large_obj`
  - `test_lifecycle_cloud_transition_target_by_bucket`
  - `test_lifecycle_cloud_transition_target_by_bucket_multiple_buckets`
  - `test_restore_object_temporary`
  - `test_restore_object_permanent`
  - `test_read_through`
  - `test_restore_noncur_obj`
  - `test_list_objects_restore_status`
  - `test_list_object_versions_restore_status`
- ceph extension to bucket logging not supported at client:
  - `test_bucket_logging_key_filter_s`
  - `test_bucket_logging_key_filter_j`
  - `test_bucket_logging_flush_empty`
  - `test_bucket_logging_flush_j`
  - `test_bucket_logging_flush_s`
  - `test_bucket_logging_flush_j_single`
  - `test_bucket_logging_flush_s_single`
  - `test_bucket_logging_concurrent_flush_j`
  - `test_bucket_logging_concurrent_flush_s`
  - `test_bucket_logging_concurrent_flush_j_single`
  - `test_bucket_logging_concurrent_flush_s_single`
  - `test_bucket_logging_put_and_flush`
  - `test_bucket_logging_permission_change_j`
  - `test_put_bucket_logging_tenant_j`
  - `test_put_bucket_logging_account_j`
  - `test_put_bucket_logging_extensions`
  - `test_bucket_logging_mpu_j`
  - `test_bucket_logging_mpu_versioned_j`
  - `test_bucket_logging_event_type_j`
  - `test_bucket_logging_event_type_s`
  - `test_bucket_logging_roll_time`
  - `test_bucket_logging_object_meta`
  - `test_bucket_logging_cleanup_bucket_deletion_j`
  - `test_bucket_logging_cleanup_bucket_deletion_j_single`
  - `test_bucket_logging_cleanup_disabling_j`
  - `test_bucket_logging_cleanup_disabling_j_single`
  - `test_bucket_logging_cleanup_updating_j`
  - `test_bucket_logging_cleanup_updating_j_single`
  - `test_bucket_logging_notupdating_j`
  - `test_bucket_logging_notupdating_j_single`
  - `test_bucket_logging_cleanup_bucket_deletion_s`
  - `test_bucket_logging_cleanup_bucket_deletion_s_single`
  - `test_bucket_logging_cleanup_disabling_s`
  - `test_bucket_logging_cleanup_disabling_s_single`
  - `test_bucket_logging_cleanup_updating_s`
  - `test_bucket_logging_cleanup_updating_s_single`
  - `test_bucket_logging_notupdating_s`
  - `test_bucket_logging_notupdating_s_single`
  - `test_bucket_logging_target_cleanup_j`
  - `test_bucket_logging_target_cleanup_j_single`
  - `test_bucket_logging_target_cleanup_s`
  - `test_bucket_logging_target_cleanup_s_single`
  - `test_bucket_logging_cleanup_bucket_concurrent_deletion_j`
  - `test_bucket_logging_cleanup_bucket_concurrent_deletion_j_single`
  - `test_bucket_logging_cleanup_concurrent_disabling_j`
  - `test_bucket_logging_cleanup_concurrent_disabling_j_single`
  - `test_bucket_logging_cleanup_concurrent_updating_j`
  - `test_bucket_logging_cleanup_concurrent_updating_j_single`
  - `test_bucket_logging_cleanup_bucket_concurrent_deletion_s`
  - `test_bucket_logging_cleanup_bucket_concurrent_deletion_s_single`
  - `test_bucket_logging_cleanup_concurrent_disabling_s`
  - `test_bucket_logging_cleanup_concurrent_disabling_s_single`
  - `test_bucket_logging_cleanup_concurrent_updating_s`
  - `test_bucket_logging_cleanup_concurrent_updating_s_single`
  - `test_bucket_logging_part_cleanup_concurrent_updating_s`
  - `test_bucket_logging_part_cleanup_concurrent_disabling_s`
  - `test_bucket_logging_part_cleanup_concurrent_deletion_s`
  - `test_bucket_logging_part_cleanup_concurrent_updating_j`
  - `test_bucket_logging_part_cleanup_concurrent_disabling_j`
  - `test_bucket_logging_part_cleanup_concurrent_deletion_j`
  - `test_bucket_logging_part_cleanup_updating_s`
  - `test_bucket_logging_part_cleanup_disabling_s`
  - `test_bucket_logging_part_cleanup_deletion_s`
  - `test_bucket_logging_part_cleanup_updating_j`
  - `test_bucket_logging_part_cleanup_disabling_j`
  - `test_bucket_logging_part_cleanup_deletion_j`
  - `test_bucket_logging_conf_updating_roll_s`
  - `test_bucket_logging_conf_updating_roll_j`
  - `test_bucket_logging_conf_updating_pfx_s`
  - `test_bucket_logging_conf_updating_pfx_j`
  - `test_bucket_logging_conf_concurrent_updating_roll_s`
  - `test_bucket_logging_conf_concurrent_updating_roll_j`
  - `test_bucket_logging_conf_concurrent_updating_pfx_s`
  - `test_bucket_logging_conf_concurrent_updating_pfx_j`
- got empty parameter set for (source_mode_key, source_storage_class, dest_storage_class):
  - `test_lifecycle_transition_encrypted[NOTSET]`
- no cloud_storage_class configured:
  - `test_lifecycle_cloud_transition`
- requires 2 or more storage classes:
  - `test_lifecycle_plain_null_version_current_transition`
- requires 3 or more storage classes:
  - `test_lifecycle_transition`
  - `test_lifecycle_transition_single_rule_multi_trans`
  - `test_lifecycle_set_noncurrent_transition`
  - `test_lifecycle_noncur_transition`
