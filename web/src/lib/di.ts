import { httpAccessKeysService, type AccessKeysService } from './models/accessKeys/AccessKeysService';
import { createPublicApiClient, type PublicApiClient } from './api/public';
import type { AuthService } from './models/auth/AuthService';
import { CALLBACK_PATH, SIGNED_OUT_PATH } from './models/auth/guard';
import { PylorosAuthService } from './models/auth/PylorosAuthService';
import { storageTransactionStore } from './models/auth/transactionStore';
import { loadConfig, type AppConfig } from './models/config';
import { ConsistencyToken, createApiFetch, type ApiFetch } from './models/http/apiFetch';
import { ChangeFeed } from './models/changes/ChangeFeed';
import { httpChangesApi } from './models/changes/ChangesApi';
import { httpDriveApi, type DriveApi } from './models/drive/DriveApi';
import { httpFileRequestsApi, type FileRequestsApi } from './models/sharing/FileRequestsApi';
import { httpLinksApi, type LinksApi } from './models/sharing/LinksApi';
import type { AiAdminApi } from './models/ai/AiAdminApi';
import { httpAiAdminApi } from './models/ai/httpAiAdminApi';
import { httpInsightsApi } from './models/ai/httpInsightsApi';
import type { InsightsApi } from './models/ai/InsightsApi';
import type { AnnotationsApi } from './models/annotations/AnnotationsApi';
import { httpAnnotationsApi } from './models/annotations/httpAnnotationsApi';
import type { CommentsApi } from './models/comments/CommentsApi';
import { httpCommentsApi } from './models/comments/httpCommentsApi';
import { httpLabelsApi } from './models/labels/httpLabelsApi';
import type { LabelsApi } from './models/labels/LabelsApi';
import { httpMetadataApi } from './models/metadata/httpMetadataApi';
import type { MetadataApi } from './models/metadata/MetadataApi';
import { httpFileContent, type FileContent } from './models/preview/content';
import { httpSearchApi } from './models/search/httpSearchApi';
import { httpThumbnails, type ThumbnailService } from './models/thumbnails/ThumbnailService';
import type { SearchApi } from './models/search/SearchApi';
import { createPdfLoader, type PdfLoader } from './models/preview/pdf';
import { httpSharingApi, type SharingApi } from './models/sharing/SharingApi';
import { browserSaveFile, createDownloader, type Downloader } from './models/drive/download';
import { TusUploadService } from './models/upload/TusUploadService';
import type { UploadService } from './models/upload/UploadService';
import { UploadUrlStorage } from './models/upload/uploadStorage';
import { httpVersionsApi, type VersionsApi } from './models/versions/VersionsApi';
import type { HooksApi } from './models/hooks/HooksApi';
import { httpHooksApi } from './models/hooks/httpHooksApi';
import { httpWebhooksApi } from './models/webhooks/httpWebhooksApi';
import type { WebhooksApi } from './models/webhooks/WebhooksApi';
import type { CreditsApi } from './models/credits/CreditsApi';
import { httpCreditsApi } from './models/credits/httpCreditsApi';
import { httpLegalHoldsApi } from './models/legalHolds/httpLegalHoldsApi';
import type { LegalHoldsApi } from './models/legalHolds/LegalHoldsApi';
import { httpRetentionApi } from './models/retention/httpRetentionApi';
import type { RetentionApi } from './models/retention/RetentionApi';
import { httpSitesApi } from './models/sites/httpSitesApi';
import type { SitesApi } from './models/sites/SitesApi';
import { httpStorageApi } from './models/storage/httpStorageApi';
import { httpUsageApi } from './models/usage/httpUsageApi';
import type { UsageApi } from './models/usage/UsageApi';
import type { StorageApi } from './models/storage/StorageApi';

/** Everything view models get injected with, built once per page load. */
export interface Services {
	config: AppConfig;
	auth: AuthService;
	api: ApiFetch;
	drives: DriveApi;
	versions: VersionsApi;
	sharing: SharingApi;
	links: LinksApi;
	fileRequests: FileRequestsApi;
	downloads: Downloader;
	uploads: UploadService;
	/** One change-feed poller per page load, shared by the open view models. */
	changes: ChangeFeed;
	/** File previews: content from the download endpoint, and one pdf.js worker per page load. */
	preview: { content: FileContent; loadPdf: PdfLoader };
	/** Thumbnails of pictures, for the grid and the preview. */
	thumbnails: ThumbnailService;
	/** Phase-3 areas: metadata and schemas, labels, annotations, comments and search, each an HTTP client of the API. */
	metadata: MetadataApi;
	labels: LabelsApi;
	annotations: AnnotationsApi;
	comments: CommentsApi;
	search: SearchApi;
	/** Phase-4a: the caller's S3 access keys and WebDAV app passwords. */
	accessKeys: AccessKeysService;
	/** Phase 5: webhook subscriptions and upload hooks. */
	webhooks: WebhooksApi;
	hooks: HooksApi;
	/** Phase 6: a file's IPFS pins and Arweave archives, published sites, the tenant's credits. */
	storage: StorageApi;
	sites: SitesApi;
	credits: CreditsApi;
	/** Quotas: the caller's and the organization's storage usage, and Admin → Usage. */
	usage: UsageApi;
	/** Admin → Retention: retention policies and legal holds, each behind its own permission. */
	retention: RetentionApi;
	legalHolds: LegalHoldsApi;
	/** AI insights of a file, and Admin → AI: the organization's consent. */
	insights: InsightsApi;
	aiAdmin: AiAdminApi;
}

/**
 * What the public share-link (`/s/[token]`) and file-request (`/r/[token]`) pages get: the API
 * without a session. Loading them builds no auth service, so an anonymous visitor never loads one.
 */
export interface PublicServices {
	config: AppConfig;
	/** Token-only client: never sends a user's tokens, even once the visitor has signed in. */
	publicApi: PublicApiClient;
	/**
	 * The signed-in services, loaded on first call (`loadServices`). Only a file request that
	 * requires sign-in calls it; it signs in through `auth` and uploads through `api` / `uploads`.
	 */
	signedIn: () => Promise<Services>;
}

let pendingConfig: Promise<AppConfig> | null = null;
let pending: Promise<Services> | null = null;
let current: Services | null = null;
let pendingPublic: Promise<PublicServices> | null = null;
let currentPublic: PublicServices | null = null;

function loadConfigOnce(): Promise<AppConfig> {
	pendingConfig ??= loadConfig(fetch).catch((error: unknown) => {
		pendingConfig = null;
		throw error;
	});
	return pendingConfig;
}

async function build(): Promise<Services> {
	const config = await loadConfigOnce();
	const origin = window.location.origin;
	const auth = new PylorosAuthService({
		issuer: config.issuer,
		clientId: config.clientId,
		redirectUri: origin + CALLBACK_PATH,
		postLogoutRedirectUri: origin + SIGNED_OUT_PATH,
		navigate: (url) => window.location.assign(url),
		transactions: storageTransactionStore(window.sessionStorage)
	});
	const consistency = new ConsistencyToken();
	const api = createApiFetch({ baseUrl: config.apiBaseUrl, tokens: auth, consistency });
	current = {
		config,
		auth,
		api,
		drives: httpDriveApi(api),
		versions: httpVersionsApi(api),
		sharing: httpSharingApi(api),
		links: httpLinksApi(api),
		fileRequests: httpFileRequestsApi(api),
		downloads: createDownloader(api, browserSaveFile(document)),
		uploads: new TusUploadService({
			apiBaseUrl: config.apiBaseUrl,
			tokens: auth,
			urlStorage: new UploadUrlStorage(window.sessionStorage)
		}),
		changes: new ChangeFeed(httpChangesApi(api, consistency)),
		preview: { content: httpFileContent(api), loadPdf: createPdfLoader() },
		thumbnails: httpThumbnails(api),
		metadata: httpMetadataApi(api),
		labels: httpLabelsApi(api),
		annotations: httpAnnotationsApi(api),
		comments: httpCommentsApi(api),
		search: httpSearchApi(api),
		accessKeys: httpAccessKeysService(api),
		webhooks: httpWebhooksApi(api),
		hooks: httpHooksApi(api),
		storage: httpStorageApi(api),
		sites: httpSitesApi(api),
		credits: httpCreditsApi(api),
		usage: httpUsageApi(api),
		retention: httpRetentionApi(api),
		legalHolds: httpLegalHoldsApi(api),
		insights: httpInsightsApi(api),
		aiAdmin: httpAiAdminApi(api)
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

async function buildPublic(): Promise<PublicServices> {
	const config = await loadConfigOnce();
	currentPublic = {
		config,
		publicApi: createPublicApiClient({ baseUrl: config.apiBaseUrl }),
		signedIn: loadServices
	};
	return currentPublic;
}

/** Loads the runtime config and wires the public services; safe to call repeatedly. */
export function loadPublicServices(): Promise<PublicServices> {
	pendingPublic ??= buildPublic().catch((error: unknown) => {
		pendingPublic = null;
		throw error;
	});
	return pendingPublic;
}

/** The wired public services. Public pages render only after their layout loaded them. */
export function publicServices(): PublicServices {
	if (!currentPublic) throw new Error('publicServices() called before loadPublicServices() finished');
	return currentPublic;
}
