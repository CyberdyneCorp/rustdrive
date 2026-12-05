/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeCommentsApi } from '$lib/models/comments/FakeCommentsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { CommentsVM } from '$lib/viewmodels/comments/CommentsVM.svelte';
import CommentsPanel from './CommentsPanel.svelte';

async function openPanel() {
	const api = new FakeCommentsApi();
	api.addFile('f', 'comment');
	const vm = new CommentsVM({
		comments: api,
		readers: { readersOf: async () => ['ada', 'grace'] },
		me: 'ada',
		timers: new FakeTimers()
	});
	await vm.open('f');
	await vm.loadReaders('d');
	render(CommentsPanel, { vm });
	return { api, vm };
}

describe('CommentsPanel', () => {
	it('posts with a mention picked from the readers and renders the body as Markdown', async () => {
		await openPanel();
		const box = screen.getByRole('textbox', { name: 'New comment' });

		await userEvent.type(box, '**Check** this @g');
		await userEvent.click(screen.getByRole('button', { name: '@grace' }));
		await userEvent.click(screen.getByRole('button', { name: 'Comment' }));

		const [thread] = screen.getAllByTestId('thread');
		expect(within(thread!).getByText('Check').tagName).toBe('STRONG');
		expect(thread).toHaveTextContent('Check this @grace');
		expect(box).toHaveValue('');
	});

	it('names the users the server refused and keeps the text', async () => {
		await openPanel();
		await userEvent.type(screen.getByRole('textbox', { name: 'New comment' }), 'Hi @mallory');
		await userEvent.click(screen.getByRole('button', { name: 'Comment' }));

		expect(screen.getByTestId('invalid-mentions')).toHaveTextContent('mallory');
		expect(screen.getByRole('textbox', { name: 'New comment' })).toHaveValue('Hi @mallory');
	});

	it('replies, resolves and shows a deleted root as a placeholder', async () => {
		const { api } = await openPanel();
		await userEvent.type(screen.getByRole('textbox', { name: 'New comment' }), 'Root');
		await userEvent.click(screen.getByRole('button', { name: 'Comment' }));

		await userEvent.click(screen.getByRole('button', { name: 'Reply' }));
		await userEvent.type(screen.getByRole('textbox', { name: 'Reply' }), 'A reply');
		await userEvent.click(screen.getByRole('button', { name: 'Reply' }));
		expect(screen.getAllByTestId('comment').map((c) => c.textContent)).toEqual([
			expect.stringContaining('Root'),
			expect.stringContaining('A reply')
		]);

		await userEvent.click(screen.getByRole('button', { name: 'Resolve' }));
		expect(screen.getByText('Resolved by ada')).toBeInTheDocument();

		const root = screen.getAllByTestId('comment')[0]!;
		await userEvent.click(within(root).getByRole('button', { name: 'Delete' }));
		expect(screen.getByText('This comment was deleted.')).toBeInTheDocument();
		expect(api.comments.size).toBe(2);
	});
});
