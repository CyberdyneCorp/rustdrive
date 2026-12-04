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
}

export class ConfigError extends Error {
	override name = 'ConfigError';
}

const URL_FIELDS = ['issuer', 'apiBaseUrl'] as const;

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
	return {
		issuer: record.issuer as string,
		clientId: record.clientId as string,
		apiBaseUrl: record.apiBaseUrl as string
	};
}

export async function loadConfig(fetchFn: typeof fetch, url = '/config.json'): Promise<AppConfig> {
	const response = await fetchFn(url, { cache: 'no-store' });
	if (!response.ok) throw new ConfigError(`${url} returned ${response.status}`);
	return parseConfig(await response.json());
}
