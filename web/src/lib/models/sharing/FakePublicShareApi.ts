import { LINK_PASSWORD_HEADER, type PublicApiClient, type PublicScope, type PublicShare, type ShareLinkOptions } from '$lib/api/public';
import type { Schema } from '$lib/api/generated';
import { ApiError } from '../problem';

type PublicNode = Schema<'PublicNode'>;

const AT = '2026-12-01T10:00:00Z';

function problem(status: number, code: string, title: string): ApiError {
	return new ApiError({ status, code, title });
}

/**
 * One share link over an in-memory tree, with the server's public rules: an unknown token or a
 * node outside the linked subtree is 404, a gone link 410, a missing or wrong password 401
 * `password_required`, and a download past the cap 410. A thumbnail is served for a node with
 * `hasThumbnail` on a link without a cap, and is never counted as a download.
 */
export class FakePublicShareApi implements Pick<PublicApiClient, 'shareLink' | 'request'> {
	readonly token = 'tok';
	readonly nodes = new Map<string, PublicNode>();
	readonly parents = new Map<string, string>();
	readonly root: PublicNode;
	role: Schema<'LinkRole'> = 'view';
	password: string | null = null;
	downloadsLeft: number | null = null;
	gone = false;
	pageSize = 100;
	/** Every call, as `shareLink:<nodeId>:<password>`, `content:<nodeId>:<password>` or `thumbnail:<nodeId>:<password>`. */
	readonly calls: string[] = [];
	#next = 1;

	constructor(kind: PublicNode['kind'] = 'folder', name = 'Shared folder') {
		this.root = this.#node(kind, name);
	}

	add(parentId: string, kind: PublicNode['kind'], name: string, size = 10): PublicNode {
		const node = this.#node(kind, name, size);
		this.parents.set(node.id, parentId);
		return node;
	}

	/** Adds a JPEG photo that has a thumbnail. */
	addPhoto(parentId: string, name: string): PublicNode {
		const node = { ...this.add(parentId, 'file', name, 2048), mimeType: 'image/jpeg', hasThumbnail: true };
		this.nodes.set(node.id, node);
		return node;
	}

	async shareLink(token: string, options: ShareLinkOptions = {}): Promise<PublicShare> {
		this.calls.push(`shareLink:${options.nodeId ?? ''}:${options.password ?? ''}`);
		const node = this.#capped(this.#resolve(token, options.password, options.nodeId));
		const all = [...this.parents].filter(([, parent]) => parent === node.id).map(([id]) => this.#capped(this.nodes.get(id)!));
		const start = options.pageToken ? Number(options.pageToken) : 0;
		const end = start + (options.pageSize ?? this.pageSize);
		return {
			node,
			rootId: this.root.id,
			role: this.role,
			children: all.slice(start, end),
			nextPageToken: end < all.length ? String(end) : null,
			downloadsLeft: this.downloadsLeft
		};
	}

	async request(scope: PublicScope, token: string, subpath = '', init?: RequestInit): Promise<Response> {
		const url = new URL(subpath, 'http://fake.invalid');
		const nodeId = url.searchParams.get('nodeId') ?? undefined;
		const password = new Headers(init?.headers).get(LINK_PASSWORD_HEADER) ?? undefined;
		if (scope === 's' && url.pathname === '/thumbnail') return this.#thumbnail(token, password, nodeId);
		this.calls.push(`content:${nodeId ?? ''}:${password ?? ''}`);
		if (scope !== 's' || url.pathname !== '/content') throw problem(404, 'not_found', 'Not found.');
		const node = this.#resolve(token, password, nodeId);
		if (this.downloadsLeft === 0) throw problem(410, 'link_gone', 'Gone.');
		if (this.downloadsLeft !== null) this.downloadsLeft -= 1;
		return new Response(`content of ${node.name}`);
	}

	#thumbnail(token: string, password: string | undefined, nodeId: string | undefined): Response {
		this.calls.push(`thumbnail:${nodeId ?? ''}:${password ?? ''}`);
		const node = this.#capped(this.#resolve(token, password, nodeId));
		if (!node.hasThumbnail) throw problem(404, 'no_thumbnail', 'No thumbnail.');
		return new Response(`jpeg of ${node.name}`, { headers: { 'content-type': 'image/jpeg' } });
	}

	/** On a link with a download cap no node has a thumbnail. */
	#capped(node: PublicNode): PublicNode {
		return this.downloadsLeft === null ? node : { ...node, hasThumbnail: false };
	}

	#resolve(token: string, password: string | undefined, nodeId?: string): PublicNode {
		if (token !== this.token) throw problem(404, 'not_found', 'Not found.');
		if (this.gone) throw problem(410, 'link_gone', 'Gone.');
		if (this.password !== null && password !== this.password) {
			throw problem(401, 'password_required', 'This link needs its password.');
		}
		const node = this.nodes.get(nodeId ?? this.root.id);
		if (!node || !this.#inSubtree(node.id)) throw problem(404, 'not_found', 'Not found.');
		return node;
	}

	#inSubtree(id: string): boolean {
		for (let at: string | undefined = id; at; at = this.parents.get(at)) {
			if (at === this.root.id) return true;
		}
		return false;
	}

	#node(kind: PublicNode['kind'], name: string, size = 0): PublicNode {
		const node: PublicNode = { id: `node-${this.#next++}`, kind, name, size, modifiedAt: AT, mimeType: kind === 'file' ? 'text/plain' : null };
		this.nodes.set(node.id, node);
		return node;
	}
}
