import type { Schema } from '$lib/api/generated';

/**
 * An S3 access key or a WebDAV app password as its owner sees it (access-keys spec): key ID
 * (`RDK…`, also the S3 access key ID and the WebDAV username), kind, label, scope (`readOnly`,
 * `rootId`), creation, expiry and last use. Never the secret.
 */
export type AccessKey = Schema<'AccessKey'>;
export type AccessKeyKind = Schema<'AccessKeyKind'>;

/** `POST /v1/access-keys`. */
export type NewAccessKey = Schema<'CreateAccessKeyRequest'>;

/** The answer to creating a credential: the only time its secret is returned. */
export type CreatedAccessKey = Schema<'CreatedAccessKey'>;

/** The caller as the API sees it (`GET /v1/me`): subject, tenant, product roles and scopes. */
export type Caller = Schema<'Me'>;

/** At most 100 characters (the API's limit), none of them control characters. */
export const MAX_LABEL_LENGTH = 100;

/** Whether the API accepts `label`: 1 to 100 characters, no control characters. */
export function isAccessKeyLabel(label: string): boolean {
	const length = [...label].length;
	return length >= 1 && length <= MAX_LABEL_LENGTH && !/\p{Cc}/u.test(label);
}

/**
 * Whether the caller holds only the guest role (or none), the server's "guest only" (decision
 * A12): such a caller may not create credentials.
 */
export function isGuestOnly(caller: Pick<Caller, 'roles'>): boolean {
	return !caller.roles.some((role) => role !== 'guest');
}
