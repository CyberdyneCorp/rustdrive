/** @vitest-environment jsdom */
import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { describe, expect, it } from 'vitest';
import { FakeInsightsApi, insightsOf, MAKING, NONE, WAITING } from '$lib/models/ai/FakeInsightsApi';
import type { Insights, InsightsAnswer } from '$lib/models/ai/types';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { InsightsVM } from '$lib/viewmodels/ai/InsightsVM.svelte';
import { FileLabelsVM } from '$lib/viewmodels/labels/FileLabelsVM.svelte';
import InsightsPanel from './InsightsPanel.svelte';

const HOSTILE = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script> **bold** [here](https://evil.example) https://evil.example';

async function show(canDescribe: boolean, ...answers: InsightsAnswer[]) {
	const api = new FakeInsightsApi();
	const labelsApi = new FakeLabelsApi();
	const finance = await labelsApi.createLabel({ name: 'finance', color: '#2e7d32' });
	const legal = await labelsApi.createLabel({ name: 'legal', color: '#2e7d32' });
	labelsApi.addFile('f1');
	const timers = new FakeTimers();
	const labels = new FileLabelsVM({ labels: labelsApi, timers });
	const vm = new InsightsVM({ insights: api, labels, clipboard: { writeText: async () => undefined }, timers });
	api.answer('f1', ...answers.map((a) => (a.kind === 'ready' ? { ...a, insights: { ...a.insights, suggestedLabels: [finance, legal] } } : a)));
	await Promise.all([vm.open({ id: 'f1', canDescribe }), labels.open('f1')]);
	const { container } = render(InsightsPanel, { vm });
	return { api, labelsApi, timers, vm, container };
}

const ready = (changes: Partial<Insights> = {}) => insightsOf('f1', changes);

async function violations(container: Element): Promise<string[]> {
	// jsdom does no layout, so contrast cannot be measured here; the Playwright flow measures it.
	const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
	return results.violations.map((violation) => `${violation.id}: ${violation.help}`);
}

describe('InsightsPanel', () => {
	it('shows markup in every part of an answer as text, with no element or link made from it', async () => {
		const { container } = await show(true, ready({ summary: HOSTILE, text: HOSTILE, language: '"><b>', provider: '<b>x</b>', models: ['<i>m</i>'] }));
		expect(screen.getByTestId('insights-summary').textContent).toBe(HOSTILE);
		expect(screen.getByTestId('insights-text').textContent).toBe(HOSTILE);
		expect(container.querySelectorAll('img, script, a, strong, b, i')).toHaveLength(0);
		expect('__pwned' in window).toBe(false);
	});

	it('says that an AI wrote it, and what it is based on', async () => {
		await show(true, ready({ truncated: true, outdated: true }));
		expect(screen.getByText('Written by AI. May be wrong.')).toBeInTheDocument();
		expect(screen.getByText('Only the beginning of the file was read.')).toBeInTheDocument();
		expect(screen.getByText(/Made by an earlier version/)).toBeInTheDocument();
	});

	it('says next to Describe that the file is sent to the provider, then shows the progress without Delete', async () => {
		const { api } = await show(true, NONE, MAKING);
		const button = screen.getByRole('button', { name: 'Describe' });
		expect(button).toHaveAccessibleDescription(/sends this file's content to your organization's AI provider/);
		expect(api.calls).toEqual(['read:f1']);
		await userEvent.click(button);
		expect(screen.getByText('Describing the file')).toBeInTheDocument();
		expect(screen.queryByRole('button')).toBeNull();
		expect(screen.getByRole('heading', { name: 'AI insights' })).toHaveFocus();
	});

	it('says that the file waits while the provider is down, without Delete', async () => {
		await show(true, WAITING);
		expect(screen.getByText(/The file waits/)).toBeInTheDocument();
		expect(screen.queryByRole('button')).toBeNull();
	});

	it('announces the arrival in a polite region and leaves the focus where it is', async () => {
		const { timers, container } = await show(true, MAKING, ready());
		const elsewhere = document.createElement('button');
		document.body.append(elsewhere);
		elsewhere.focus();
		const region = screen.getByTestId('insights-announcement');
		expect(region).toHaveAttribute('role', 'status');
		expect(region.textContent).toBe('');
		timers.flush();
		await waitFor(() => expect(region).toHaveTextContent('AI insights are ready.'));
		expect(container.querySelector('[data-testid="insights-announcement"]')).toBe(region);
		expect(elsewhere).toHaveFocus();
		elsewhere.remove();
	});

	it('names the label of each Accept, attaches on the click only, and keeps the focus in the panel', async () => {
		const { labelsApi } = await show(true, ready());
		expect(await labelsApi.labelsOf('f1')).toEqual([]);
		const accept = screen.getByRole('button', { name: 'Accept label finance' });
		expect(screen.getByRole('button', { name: 'Accept label legal' })).toBeInTheDocument();
		accept.focus();
		await userEvent.keyboard('{Enter}');
		await waitFor(() => expect(screen.queryByText('finance')).toBeNull());
		expect((await labelsApi.labelsOf('f1')).map((l) => l.name)).toEqual(['finance']);
		expect(screen.getByRole('heading', { name: 'AI insights' })).toHaveFocus();
	});

	it('offers a viewer neither Accept nor Delete', async () => {
		await show(false, ready());
		expect(within(screen.getByRole('list')).getByText('finance')).toBeInTheDocument();
		expect(screen.queryByRole('button')).toBeNull();
	});

	it('copies the text of a picture', async () => {
		await show(true, ready({ text: 'INVOICE 12' }));
		await userEvent.click(screen.getByRole('button', { name: 'Copy text' }));
		expect(screen.getByText('Copied.')).toBeInTheDocument();
	});

	it('gives the reason of an attempt that made none', async () => {
		await show(true, { kind: 'none', reason: 'no_text', retryAfterSeconds: 0 });
		expect(screen.getByTestId('insights-reason')).toHaveTextContent('No insights were made. The file has nothing in it to describe.');
		expect(screen.queryByRole('button', { name: 'Describe' })).toBeNull();
	});

	it('passes an axe check in every state', async () => {
		const states = [[ready({ text: 'INVOICE 12', truncated: true, outdated: true })], [NONE], [MAKING], [WAITING], [{ kind: 'none', reason: 'timeout', retryAfterSeconds: 9 } as const]];
		for (const answers of states) {
			const { container } = await show(true, ...answers);
			expect(await violations(container)).toEqual([]);
			container.remove();
		}
	});
});
