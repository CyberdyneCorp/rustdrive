import type { AccessKeyKind } from './types';

/**
 * Where clients reach the protocols, from the runtime config: the S3 endpoint URL and the WebDAV
 * mount URL. Either may be unset when the deployment does not publish it.
 */
export interface AccessEndpoints {
	s3Url?: string;
	davUrl?: string;
}

/** The URL a client of `kind` connects to, or null when the deployment does not publish it. */
export function connectionUrl(kind: AccessKeyKind, endpoints: AccessEndpoints): string | null {
	return (kind === 's3' ? endpoints.s3Url : endpoints.davUrl) ?? null;
}
