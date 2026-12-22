import { describe, expect, it, vi } from 'vitest';
import { FakeInsightsApi, insightsOf, MAKING, NONE, WAITING } from '$lib/models/ai/FakeInsightsApi';
import type { InsightsAnswer } from '$lib/models/ai/types';
import { SessionExpiredError } from '$lib/models/auth/AuthService';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { FileLabelsVM } from '../labels/FileLabelsVM.svelte';
import { InsightsVM, POLL_FAILURE_SECONDS } from './InsightsVM.svelte';

const FILE = { id: 'f1', canDescribe: true };
const OTHER = { id: 'f2', canDescribe: true };

const failure = (status: number, code: string, retryAfter?: number) => new ApiError({ status, code, title: 'Problem' }, retryAfter);
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

function setup() {
	const api = new FakeInsightsApi();
	const labelsApi = new FakeLabelsApi();
	const timers = new FakeTimers();
	const labels = new FileLabelsVM({ labels: labelsApi, timers: new FakeTimers() });
	const copied: string[] = [];
	const clipboard = { writeText: async (text: string) => void copied.push(text) };
	const vm = new InsightsVM({ insights: api, labels, clipboard, timers });
	const waits = () => [...timers.pending.values()].map((timer) => timer.ms);
	const tickTimers = async () => {
		timers.flush();
		await settled();
	};
	return { api, labelsApi, labels, timers, waits, tickTimers, copied, clipboard, vm };
}

async function opened(...answers: Array<InsightsAnswer | Error>) {
	const world = setup();
	world.api.answer('f1', ...answers);
	await world.vm.open(FILE);
	return world;
}

describe('InsightsVM: what is offered', () => {
	it('offers Describe to somebody who may ask, and reading asks for nothing', async () => {
		const { vm, api } = await opened(NONE);
		expect([vm.visible, vm.canAsk, vm.mayAsk, vm.canDelete]).toEqual([true, true, true, false]);
		expect(api.calls).toEqual(['read:f1']);
	});

	it('shows no panel to a viewer without insights, whatever the reason', async () => {
		const { vm, api } = setup();
		api.answer('f1', { kind: 'none', reason: 'damaged', retryAfterSeconds: 0 });
		const opening = vm.open({ id: 'f1', canDescribe: false });
		expect(vm.visible).toBe(false);
		await opening;
		expect([vm.visible, vm.canAsk]).toEqual([false, false]);
		await vm.describe();
		expect(api.calls).toEqual(['read:f1']);
	});

	it('shows a viewer the insights that exist, read-only', async () => {
		const { vm, api } = setup();
		api.answer('f1', insightsOf('f1'));
		await vm.open({ id: 'f1', canDescribe: false });
		expect([vm.visible, vm.canDelete, vm.canAccept]).toEqual([true, false, false]);
		await vm.remove();
		expect(api.calls).toEqual(['read:f1']);
	});

	it('hides while the feature is off, and says so when it goes off under an open panel', async () => {
		const { vm, api, tickTimers } = setup();
		api.answer('f2', { kind: 'off' });
		await vm.open({ id: 'f2', canDescribe: false });
		expect(vm.visible).toBe(false);

		api.answer('f1', NONE, MAKING, { kind: 'off' });
		await vm.open(FILE);
		await vm.describe();
		await tickTimers();
		expect([vm.status, vm.visible]).toEqual(['off', true]);
	});

	it('explains an attempt that made none, and offers another only when that can help', async () => {
		const final = await opened({ kind: 'none', reason: 'damaged', retryAfterSeconds: 0 });
		expect([final.vm.reason, final.vm.canAsk]).toEqual(['damaged', false]);

		const later = await opened({ kind: 'none', reason: 'timeout', retryAfterSeconds: 3600 });
		expect([later.vm.canAsk, later.vm.mayAsk]).toEqual([true, false]);
		await later.vm.describe();
		expect(later.api.calls).toEqual(['read:f1']);
		expect(later.waits()).toEqual([3_600_000]);
		await later.tickTimers();
		expect(later.vm.mayAsk).toBe(true);
	});
});

describe('InsightsVM: waiting for insights', () => {
	it('reads again after each Retry-After until they are there, and announces them once', async () => {
		const { vm, api, waits, tickTimers } = await opened(NONE, MAKING, WAITING, MAKING, insightsOf('f1'));
		await vm.describe();
		expect([vm.status, waits()]).toEqual(['making', [2_000]]);
		expect(vm.announcement).toBe('');
		await tickTimers();
		expect([vm.status, waits()]).toEqual(['waiting', [60_000]]);
		await tickTimers();
		expect([vm.status, waits()]).toEqual(['making', [2_000]]);
		await tickTimers();
		expect([vm.status, waits(), vm.announcement]).toEqual(['ready', [], 'AI insights are ready.']);
		expect(api.calls).toEqual(['read:f1', 'request:f1', 'read:f1', 'read:f1', 'read:f1']);
	});

	it('announces nothing when the insights were there already', async () => {
		const { vm } = await opened(insightsOf('f1'));
		expect([vm.status, vm.announcement]).toEqual(['ready', '']);
	});

	it.each([MAKING, WAITING])('offers no delete while the answer is 202 ($state)', async (pending) => {
		const { vm, api } = await opened(pending);
		expect([vm.visible, vm.canDelete, vm.canAsk]).toEqual([true, false, false]);
		await vm.remove();
		expect(api.calls).toEqual(['read:f1']);
	});

	it('stops when the panel closes', async () => {
		const { vm, api, waits, timers } = await opened(MAKING);
		vm.close();
		expect([waits(), vm.visible]).toEqual([[], false]);
		timers.flush();
		expect(api.calls).toEqual(['read:f1']);
	});

	it('stops when the file changes, and never shows the late answer for the previous file', async () => {
		const { vm, api, timers } = await opened(MAKING);
		timers.flush();
		const poll = api.open[0]!;
		api.answer('f2', NONE);
		await vm.open(OTHER);
		expect(poll.signal!.aborted).toBe(true);

		api.settle('f1', insightsOf('f1'));
		await settled();
		expect([vm.status, vm.insights, vm.announcement]).toEqual(['none', null, '']);
		expect(timers.pending.size).toBe(0);
	});

	it('drops late answers of every kind after the file changed', async () => {
		for (const late of [MAKING, NONE, { kind: 'off' } as const, failure(500, 'internal'), failure(409, 'conflict'), failure(404, 'not_found')]) {
			const { vm, api, waits } = await opened(NONE);
			const asking = vm.describe();
			api.answer('f2', insightsOf('f2'));
			await vm.open(OTHER);
			api.settle('f1', late);
			await asking;
			expect(vm.insights?.fileId).toBe('f2');
			expect([vm.status, vm.message, vm.errors.error, waits()]).toEqual(['ready', null, null, []]);
		}
	});

	it('stops when the session ends', async () => {
		const { vm, waits, tickTimers } = await opened(MAKING, new SessionExpiredError());
		await tickTimers();
		expect(vm.errors.error?.signInRequired).toBe(true);
		expect(waits()).toEqual([]);
	});

	it('goes on after a passing failure, at the pace the server or the client sets', async () => {
		const { vm, waits, tickTimers } = await opened(MAKING, new TypeError('offline'), failure(503, 'unavailable', 5), insightsOf('f1'));
		await tickTimers();
		expect([vm.status, vm.errors.error, waits()]).toEqual(['making', null, [POLL_FAILURE_SECONDS * 1000]]);
		await tickTimers();
		expect(waits()).toEqual([5_000]);
		await tickTimers();
		expect(vm.status).toBe('ready');
	});

	it.each([404, 410])('forgets everything when the file is gone (%i)', async (status) => {
		const { vm, waits, tickTimers } = await opened(MAKING, failure(status, 'gone'));
		await tickTimers();
		expect([vm.visible, vm.errors.error, waits()]).toEqual([false, null, []]);
	});
});

describe('InsightsVM: asking and deleting', () => {
	it.each([
		['ai_limit', 429, /used up/],
		['rate_limited', 429, /Wait a minute/],
		['ai_not_allowed', 409, /cannot be described/],
		['conflict', 409, /trash/],
		['forbidden', 403, /write access/]
	])('says why asking was refused: %s', async (code, status, text) => {
		const { vm } = await opened(NONE, failure(status, code, 60));
		await vm.describe();
		expect(vm.message).toMatch(text);
		expect([vm.status, vm.errors.error, vm.canAsk]).toEqual(['none', null, true]);
	});

	it('asks once for two quick clicks', async () => {
		const { vm, api } = await opened(NONE);
		const first = vm.describe();
		await vm.describe();
		api.settle('f1', MAKING);
		await first;
		expect(api.calls).toEqual(['read:f1', 'request:f1']);
	});

	it('deletes, and offers Describe again', async () => {
		const { vm } = await opened(insightsOf('f1'), NONE);
		await vm.remove();
		expect([vm.status, vm.insights, vm.canAsk, vm.announcement]).toEqual(['none', null, true, 'AI insights deleted.']);
	});

	it('counts insights somebody else deleted as deleted', async () => {
		const { vm } = await opened(insightsOf('f1'), failure(404, 'no_insights'));
		await vm.remove();
		expect([vm.status, vm.errors.error]).toEqual(['none', null]);
	});

	it('says that a 409 deleted nothing, and follows the job under way', async () => {
		const { vm, api, waits } = await opened(insightsOf('f1'), failure(409, 'conflict'), MAKING);
		await vm.remove();
		expect(vm.message).toMatch(/being made again, so nothing was deleted/);
		expect([vm.status, vm.canDelete, waits()]).toEqual(['making', false, [2_000]]);
		expect(api.calls).toEqual(['read:f1', 'remove:f1', 'read:f1']);
	});
});

describe('InsightsVM: labels and text', () => {
	async function withLabels() {
		const world = setup();
		const finance = await world.labelsApi.createLabel({ name: 'finance', color: '#2e7d32' });
		const legal = await world.labelsApi.createLabel({ name: 'legal', color: '#2e7d32' });
		world.labelsApi.addFile('f1');
		await world.labelsApi.attachLabel('f1', legal.id);
		world.api.answer('f1', insightsOf('f1', { suggestedLabels: [finance, legal], text: 'INVOICE 12' }));
		await world.vm.open(FILE);
		return { ...world, finance };
	}

	it('suggests only labels the file lacks, once its labels are known, and attaches none by itself', async () => {
		const { vm, labels, labelsApi } = await withLabels();
		expect(vm.suggestions).toEqual([]);
		await labels.open('f1');
		expect(vm.suggestions.map((l) => l.name)).toEqual(['finance']);
		expect((await labelsApi.labelsOf('f1')).map((l) => l.name)).toEqual(['legal']);
	});

	it('attaches an accepted label, which leaves the suggestions', async () => {
		const { vm, labels, finance } = await withLabels();
		await labels.open('f1');
		await vm.accept(finance);
		expect(labels.attached.map((l) => l.name)).toEqual(['finance', 'legal']);
		expect([vm.suggestions, vm.announcement]).toEqual([[], 'Label finance added.']);
	});

	it('keeps the suggestion and says so when the label could not be added', async () => {
		const { vm, labels, labelsApi, finance } = await withLabels();
		await labels.open('f1');
		labelsApi.readOnly.add('f1');
		await vm.accept(finance);
		expect(vm.message).toBe('The label finance was not added.');
		expect([vm.suggestions.length, vm.canAccept]).toEqual([1, false]);
	});

	it('copies the text, or says that it could not', async () => {
		const { vm, copied, clipboard } = await withLabels();
		await vm.copyText();
		expect([copied, vm.copied]).toEqual([['INVOICE 12'], true]);
		vi.spyOn(clipboard, 'writeText').mockRejectedValue(new Error('denied'));
		await vm.copyText();
		expect(vm.message).toMatch(/could not be copied/);
	});
});
