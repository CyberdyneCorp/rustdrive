/**
 * Runtime configuration, fetched from `/config.json` at start-up so one build serves any
 * deployment. deploy/web/Caddyfile renders it from the same variables that feed the CSP.
 */
export interface AppConfig {
	/** Pyloros issuer URL, exactly as in its discovery document. */
	issuer: string;
	/** Client ID of the `rustdrive-web` public client registered by deploy/pyloros/setup.sh. */
	clientId: string;
	/** Base URL of the Rustdrive API. */
	apiBaseUrl: string;
	/** The S3 endpoint URL shown with a new access key; absent when the deployment does not publish it. */
	s3Url?: string;
	/** The WebDAV mount URL shown with a new app password; absent when the deployment does not publish it. */
	davUrl?: string;
}

export class ConfigError extends Error {
	override name = 'ConfigError';
}

const URL_FIELDS = ['issuer', 'apiBaseUrl'] as const;
/** URLs a deployment may leave out; an empty string counts as absent. */
const OPTIONAL_URL_FIELDS = ['s3Url', 'davUrl'] as const;

function optionalUrl(record: Record<string, unknown>, field: (typeof OPTIONAL_URL_FIELDS)[number]): string | undefined {
	const value = record[field];
	if (value === undefined || value === '') return undefined;
	if (typeof value !== 'string' || !URL.canParse(value)) {
		throw new ConfigError(`config.json: "${field}" is not a URL`);
	}
	return value;
}

export function parseConfig(raw: unknown): AppConfig {
	if (typeof raw !== 'object' || raw === null) throw new ConfigError('config.json is not an object');
	const record = raw as Record<string, unknown>;
	for (const field of [...URL_FIELDS, 'clientId'] as const) {
		const value = record[field];
		if (typeof value !== 'string' || value === '') {
			throw new ConfigError(`config.json: "${field}" must be a non-empty string`);
		}
	}
	for (const field of URL_FIELDS) {
		if (!URL.canParse(record[field] as string)) {
			throw new ConfigError(`config.json: "${field}" is not a URL`);
		}
	}
	const config: AppConfig = {
		issuer: record.issuer as string,
		clientId: record.clientId as string,
		apiBaseUrl: record.apiBaseUrl as string
	};
	for (const field of OPTIONAL_URL_FIELDS) {
		const value = optionalUrl(record, field);
		if (value !== undefined) config[field] = value;
	}
	return config;
}

export async function loadConfig(fetchFn: typeof fetch, url = '/config.json'): Promise<AppConfig> {
	const response = await fetchFn(url, { cache: 'no-store' });
	if (!response.ok) throw new ConfigError(`${url} returned ${response.status}`);
	return parseConfig(await response.json());
}
