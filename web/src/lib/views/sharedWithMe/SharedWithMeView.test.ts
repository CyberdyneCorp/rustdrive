/** @vitest-environment jsdom */
import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeSharingApi } from '$lib/models/sharing/FakeSharingApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { SharedWithMeVM } from '$lib/viewmodels/sharedWithMe/SharedWithMeVM.svelte';
import SharedWithMeView from './SharedWithMeView.svelte';

describe('SharedWithMeView', () => {
	it('lists shares with sharer and role, and shows a new one when the feed reports it', async () => {
		const files = new FakeDriveApi();
		const drive = files.addDrive("Grace's drive");
		const sharing = new FakeSharingApi();
		sharing.share(files.addFolder(drive.rootId, 'Team'), 'editor', 'grace');
		const vm = new SharedWithMeVM({ sharing, downloader: { download: async () => undefined }, timers: new FakeTimers() });
		await vm.open();
		render(SharedWithMeView, { vm });

		const rows = screen.getAllByTestId('shared-item');
		expect(rows[0]).toHaveTextContent('Team');
		expect(rows[0]).toHaveTextContent('grace');
		expect(rows[0]).toHaveTextContent('Editor');
		expect(screen.getByRole('link', { name: '📁 Team' })).toHaveAttribute('href', expect.stringContaining('/folders/'));

		sharing.share(files.addFile(drive.rootId, 'plan.txt'));
		vm.onChanges({ changes: [{ kind: 'permission.added', at: 'now', fields: {} }], resync: false });

		await vi.waitFor(() => expect(screen.getAllByTestId('shared-item')).toHaveLength(2));
		expect(screen.getByRole('button', { name: 'Download plan.txt' })).toBeInTheDocument();
	});

	it('says when nothing is shared', async () => {
		const vm = new SharedWithMeVM({ sharing: new FakeSharingApi(), downloader: { download: async () => undefined }, timers: new FakeTimers() });
		await vm.open();
		render(SharedWithMeView, { vm });
		expect(screen.getByText('Nothing has been shared with you yet.')).toBeInTheDocument();
	});
});
