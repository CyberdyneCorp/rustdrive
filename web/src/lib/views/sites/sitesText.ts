import type { Site, SiteState, SiteTarget } from '$lib/models/sites/types';

export const TARGETS: readonly SiteTarget[] = ['rustdrive', 'ipfs', 'arweave'];

const TARGET_LABELS: Record<SiteTarget, string> = {
	rustdrive: 'Rustdrive',
	ipfs: 'IPFS',
	arweave: 'Arweave'
};

const TARGET_HINTS: Record<SiteTarget, string> = {
	rustdrive: 'Served by this installation on its sites domain; unpublishing stops it.',
	ipfs: 'Pinned on IPFS behind an IPNS name; copies others made may outlive an unpublish.',
	arweave: 'Stored on Arweave for good: it can never be removed, and it costs credits.'
};

const STATE_LABELS: Record<SiteState, string> = {
	building: 'Building',
	published: 'Published',
	failed: 'Failed',
	unpublished: 'Unpublished'
};

export const targetLabel = (target: SiteTarget): string => TARGET_LABELS[target];
export const targetHint = (target: SiteTarget): string => TARGET_HINTS[target];
export const stateLabel = (state: SiteState): string => STATE_LABELS[state];

/** Only `https:` URLs become links; `ipns://` and `ar://` addresses are shown as text. */
export function isWebUrl(url: string): boolean {
	return url.startsWith('https://');
}

/** What the unpublish confirmation says before the request; the server's notice follows it. */
export function unpublishWarning(site: Site): string {
	if (site.target === 'arweave') {
		return 'Only Rustdrive’s record goes: the content stays permanently available on Arweave.';
	}
	if (site.target === 'ipfs') return 'The old IPNS record may still resolve until it expires.';
	return 'The site stops being served within 60 seconds.';
}
