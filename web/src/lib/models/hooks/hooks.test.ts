import { describe, expect, it } from 'vitest';
import type { ApiFetch } from '../http/apiFetch';
import { FakeHooksApi } from './FakeHooksApi';
import { httpHooksApi } from './httpHooksApi';
import { isHookName } from './types';

const unused: ApiFetch = async () => {
	throw new Error('the stub must not call the API');
};

const WASM = new Blob([new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00])]);

describe('hook rules', () => {
	it('accepts names that fit the hook.<name> metadata namespace', () => {
		expect(isHookName('exif_extractor')).toBe(true);
		expect(isHookName('a'.repeat(123))).toBe(true);
		expect(isHookName('a'.repeat(124))).toBe(false);
		expect(isHookName('exif-extractor')).toBe(false);
		expect(isHookName('1st')).toBe(false);
		expect(isHookName('')).toBe(false);
	});
});

describe('httpHooksApi (contract stub)', () => {
	it('rejects every call with 501 without calling the API', async () => {
		const api = httpHooksApi(unused);
		await expect(api.components()).rejects.toMatchObject({ status: 501, problem: { code: 'not_implemented' } });
		await expect(api.upload('a', WASM)).rejects.toMatchObject({ status: 501 });
	});
});

describe('FakeHooksApi', () => {
	it('versions uploads per name and refuses what is not a component', async () => {
		const api = new FakeHooksApi();
		expect(await api.upload('pdf_text', WASM)).toMatchObject({ version: 1, state: 'staged' });
		expect(await api.upload('pdf_text', WASM)).toMatchObject({ version: 2 });
		await expect(api.upload('pdf_text', new Blob(['MZ']))).rejects.toMatchObject({
			status: 422,
			problem: { code: 'invalid_component' }
		});
		await expect(api.upload('Bad-Name', WASM)).rejects.toMatchObject({ status: 400 });
		expect((await api.components()).map((c) => c.version)).toEqual([1, 2]);
	});

	it('binds, rolls back within one name and refuses another name', async () => {
		const api = new FakeHooksApi();
		const v1 = await api.upload('scan', WASM);
		const v2 = await api.upload('scan', WASM);
		const other = await api.upload('other', WASM);
		const binding = await api.createBinding({ componentId: v2.id, trigger: 'pre_commit', priority: 1, enabled: true, failOpen: false });

		expect((await api.component(v2.id)).state).toBe('bound');
		expect(await api.updateBinding(binding.id, { componentId: v1.id })).toMatchObject({ componentId: v1.id, enabled: true });
		await expect(api.updateBinding(binding.id, { componentId: other.id })).rejects.toMatchObject({ status: 422 });
		await api.removeBinding(binding.id);
		expect(await api.bindings()).toEqual([]);
	});

	it('tests on a sample and refuses non-admins and unknown IDs', async () => {
		const api = new FakeHooksApi();
		const component = await api.upload('scan', WASM);

		expect((await api.test(component.id, { name: 'a.pdf', content: new Blob(['%PDF']) })).preCommit.outcome).toBe('accepted');
		expect(api.tests).toEqual([[component.id, 'a.pdf']]);
		await expect(api.runs('unknown')).rejects.toMatchObject({ status: 404 });
		api.isAdmin = false;
		await expect(api.components()).rejects.toMatchObject({ status: 403 });
	});
});
