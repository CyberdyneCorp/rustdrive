/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeLabelsApi } from '$lib/models/labels/FakeLabelsApi';
import { ApiError } from '$lib/models/problem';
import { FakeSearchApi } from '$lib/models/search/FakeSearchApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { SearchVM } from '$lib/viewmodels/search/SearchVM.svelte';
import SearchBox from './SearchBox.svelte';

async function setup() {
	const search = new FakeSearchApi();
	const labels = new FakeLabelsApi();
	await labels.createLabel({ name: 'finance', color: '#2e7d32' });
	const vm = new SearchVM({ search, labels, timers: new FakeTimers() });
	render(SearchBox, { vm });
	return { vm, search, input: screen.getByRole('combobox', { name: 'Search files' }) as HTMLInputElement };
}

describe('SearchBox', () => {
	it('marks the position of a 400 invalid_query and shows the message', async () => {
		const { input } = await setup();

		await userEvent.type(input, 'label:finance AND ({Enter}');

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Unbalanced parenthesis.');
		const mark = within(screen.getByTestId('query-error-mark')).getByText('(');
		expect(mark.tagName).toBe('MARK');
		expect(screen.getByTestId('query-error-mark').textContent).toBe('label:finance AND (');
		expect(input.getAttribute('aria-invalid')).toBe('true');
		expect(input.getAttribute('aria-describedby')).toBe(alert.id);
		// The caret is put on the marked character.
		expect([input.selectionStart, input.selectionEnd]).toEqual([18, 19]);

		await userEvent.type(input, 'a)');
		expect(screen.queryByRole('alert')).toBeNull();
		expect(input.getAttribute('aria-invalid')).toBe('false');
	});

	it('shows a failure other than invalid_query in the error panel', async () => {
		const { search, input } = await setup();
		search.search = () => Promise.reject(new ApiError({ status: 503, title: 'Search is unavailable.', code: 'unavailable' }));

		await userEvent.type(input, 'starred{Enter}');

		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain('Search is unavailable.');
		expect(within(alert).getByRole('button', { name: 'Retry' })).toBeEnabled();
		expect(input.getAttribute('aria-invalid')).toBe('false');
	});

	it('suggests fields and label names, and inserts the chosen one', async () => {
		const { input } = await setup();
		await userEvent.click(input);

		await userEvent.type(input, 'mo');
		const list = screen.getByRole('listbox', { name: 'Suggestions' });
		expect(within(list).getAllByRole('option').map((o) => o.textContent)).toEqual([expect.stringContaining('modified')]);
		await userEvent.click(within(list).getByRole('option'));
		expect(input.value).toBe('modified ');
		expect(input.selectionStart).toBe(9);

		await userEvent.clear(input);
		await userEvent.type(input, 'label:f{ArrowDown}');
		expect(input.getAttribute('aria-activedescendant')).toBe(within(list).getByRole('option').id);
		await userEvent.keyboard('{Enter}');
		expect(input.value).toBe('label:finance ');
		expect(list.hidden).toBe(true);
	});

	it('searches on Enter and offers the way back to the folder', async () => {
		const { vm, search, input } = await setup();

		await userEvent.type(input, 'name ~ "q4"{Enter}');
		expect(search.requests.map((r) => r.q)).toEqual(['name ~ "q4"']);
		expect(vm.active).toBe(true);

		await userEvent.click(screen.getByRole('button', { name: 'Back to folder' }));
		expect(vm.active).toBe(false);
		expect(screen.queryByRole('button', { name: 'Back to folder' })).toBeNull();
	});
});
