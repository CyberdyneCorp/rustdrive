import type { AuthService } from './models/auth/AuthService';
import { CALLBACK_PATH, SIGNED_OUT_PATH } from './models/auth/guard';
import { PylorosAuthService } from './models/auth/PylorosAuthService';
import { storageTransactionStore } from './models/auth/transactionStore';
import { loadConfig, type AppConfig } from './models/config';
import { createApiFetch, type ApiFetch } from './models/http/apiFetch';
import { ChangeFeed } from './models/changes/ChangeFeed';
import { httpChangesApi } from './models/changes/ChangesApi';
import { httpDriveApi, type DriveApi } from './models/drive/DriveApi';
import { browserSaveFile, createDownloader, type Downloader } from './models/drive/download';
import { TusUploadService } from './models/upload/TusUploadService';
import type { UploadService } from './models/upload/UploadService';
import { UploadUrlStorage } from './models/upload/uploadStorage';
import { httpVersionsApi, type VersionsApi } from './models/versions/VersionsApi';

/** Everything view models get injected with, built once per page load. */
export interface Services {
	config: AppConfig;
	auth: AuthService;
	api: ApiFetch;
	drives: DriveApi;
	versions: VersionsApi;
	downloads: Downloader;
	uploads: UploadService;
	/** One change-feed poller per page load, shared by the open view models. */
	changes: ChangeFeed;
}

let pending: Promise<Services> | null = null;
let current: Services | null = null;

async function build(): Promise<Services> {
	const config = await loadConfig(fetch);
	const origin = window.location.origin;
	const auth = new PylorosAuthService({
		issuer: config.issuer,
		clientId: config.clientId,
		redirectUri: origin + CALLBACK_PATH,
		postLogoutRedirectUri: origin + SIGNED_OUT_PATH,
		navigate: (url) => window.location.assign(url),
		transactions: storageTransactionStore(window.sessionStorage)
	});
	const api = createApiFetch({ baseUrl: config.apiBaseUrl, tokens: auth });
	current = {
		config,
		auth,
		api,
		drives: httpDriveApi(api),
		versions: httpVersionsApi(api),
		downloads: createDownloader(api, browserSaveFile(document)),
		uploads: new TusUploadService({
			apiBaseUrl: config.apiBaseUrl,
			tokens: auth,
			urlStorage: new UploadUrlStorage(window.sessionStorage)
		}),
		changes: new ChangeFeed(httpChangesApi(api))
	};
	return current;
}

/** Loads the runtime config and wires the services; safe to call repeatedly. */
export function loadServices(): Promise<Services> {
	pending ??= build().catch((error: unknown) => {
		pending = null;
		throw error;
	});
	return pending;
}

/** The wired services. Pages render only after the shell loaded them. */
export function services(): Services {
	if (!current) throw new Error('services() called before loadServices() finished');
	return current;
}
