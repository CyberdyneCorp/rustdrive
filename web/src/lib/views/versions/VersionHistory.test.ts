/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeVersionsApi } from '$lib/models/versions/FakeVersionsApi';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { VersionHistoryVM } from '$lib/viewmodels/versions/VersionHistoryVM.svelte';
import VersionHistory from './VersionHistory.svelte';
import { formatSize } from '../drive/driveFormat';

describe('VersionHistory', () => {
	it('restores an older version and shows the new current one', async () => {
		const files = new FakeDriveApi();
		const drive = files.addDrive('D');
		const file = files.addFile(drive.rootId, 'plan.txt');
		const versions = new FakeVersionsApi(files.files);
		versions.addVersion(file.id, 100);
		versions.addVersion(file.id, 250);
		const vm = new VersionHistoryVM({ versions, files, downloader: { download: async () => undefined }, timers: new FakeTimers() });
		await vm.open(file.id);
		const onClose = vi.fn();
		render(VersionHistory, { vm, onClose });

		const rows = screen.getAllByTestId('version');
		expect(rows[0]!.textContent).toContain('current');
		expect(within(rows[0]!).queryByRole('button', { name: 'Restore' })).toBeNull();

		await userEvent.click(within(rows[1]!).getByRole('button', { name: 'Restore' }));

		await vi.waitFor(() => expect(screen.getAllByTestId('version')).toHaveLength(3));
		const first = screen.getAllByTestId('version')[0]!;
		expect(first.textContent).toContain('#3');
		expect(first.textContent).toContain('current');
		expect(first.textContent).toContain('100 B');

		await userEvent.click(screen.getByRole('button', { name: 'Close' }));
		expect(onClose).toHaveBeenCalledOnce();
	});
});

describe('formatSize', () => {
	it('uses binary units', () => {
		expect(formatSize(0)).toBe('0 B');
		expect(formatSize(1023)).toBe('1023 B');
		expect(formatSize(1536)).toBe('1.5 KB');
		expect(formatSize(5 * 1024 ** 3)).toBe('5.0 GB');
		expect(formatSize(3 * 1024 ** 5)).toBe('3072.0 TB');
	});
});
