/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeHooksApi } from '$lib/models/hooks/FakeHooksApi';
import { ADMIN_HOOKS, type HookRunResult } from '$lib/models/hooks/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { HooksAdminVM } from '$lib/viewmodels/hooks/HooksAdminVM.svelte';
import HooksAdminView from './HooksAdminView.svelte';

const WASM = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00]);

function setup(permissions: readonly string[] = [ADMIN_HOOKS]) {
	const api = new FakeHooksApi();
	const vm = new HooksAdminVM({ api, files: new FakeDriveApi(), permissions: async () => permissions, timers: new FakeTimers() });
	return { api, vm, user: userEvent.setup() };
}

async function renderOpened(vm: HooksAdminVM) {
	await vm.open();
	return render(HooksAdminView, { vm });
}

describe('HooksAdminView', () => {
	it('shows a not-authorized page without drive.admin.hooks', async () => {
		const { vm } = setup(['drive.webhooks.manage']);
		await renderOpened(vm);

		expect(screen.getByRole('status', { name: 'Not authorized' })).toHaveTextContent('drive.admin.hooks');
		expect(screen.queryByRole('form', { name: 'Upload a component' })).toBeNull();
	});

	it('uploads a component and tests it: verdict, would-be metadata, logs, fuel and duration', async () => {
		const { api, vm, user } = setup();
		await renderOpened(vm);

		const upload = screen.getByRole('form', { name: 'Upload a component' });
		await user.type(within(upload).getByLabelText('Name'), 'exif_extractor');
		await user.upload(within(upload).getByLabelText('Component (.wasm)'), new File([WASM], 'exif.wasm', { type: 'application/wasm' }));
		await user.click(within(upload).getByRole('button', { name: 'Upload' }));
		expect(screen.getByTestId('hook-component')).toHaveTextContent('exif_extractor');

		const accepted: HookRunResult = {
			outcome: 'accepted',
			metadata: { camera: 'X100V' } as unknown as HookRunResult['metadata'],
			labels: ['photo'],
			annotations: [],
			logs: [{ level: 2, message: 'read 3 tags' }],
			fuel: 4321,
			durationMs: 12
		};
		api.testResult = { preCommit: accepted, postCommit: { ...accepted, outcome: 'completed', logs: [] } };
		const panel = screen.getByRole('region', { name: 'exif_extractor v1' });
		await user.upload(within(panel).getByLabelText('Sample file'), new File(['jpeg'], 'photo.jpg', { type: 'image/jpeg' }));
		await user.click(within(panel).getByRole('button', { name: 'Run test' }));

		const before = within(panel).getByRole('region', { name: 'Before commit' });
		expect(before).toHaveTextContent('Before commit: Accepted');
		expect(within(before).getByTestId('run-metadata')).toHaveTextContent('X100V');
		expect(within(before).getByTestId('run-logs')).toHaveTextContent('[info] read 3 tags');
		expect(before).toHaveTextContent('4321');
		expect(before).toHaveTextContent('12 ms');
		expect(before).toHaveTextContent('photo');
		expect(within(panel).getByRole('region', { name: 'After commit' })).toHaveTextContent('Completed');
		expect(api.tests).toEqual([[api.stored[0]!.id, 'photo.jpg']]);
	});

	it('clears the chosen sample file when another version is selected', async () => {
		const { api, vm, user } = setup();
		await api.upload('reject_executables', new Blob([WASM]));
		await api.upload('reject_executables', new Blob([WASM]));
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Test and runs of reject_executables v1' }));
		const first = screen.getByRole('region', { name: 'reject_executables v1' });
		await user.upload(within(first).getByLabelText('Sample file'), new File(['MZ'], 'setup.exe'));
		expect((within(first).getByLabelText('Sample file') as HTMLInputElement).files).toHaveLength(1);

		await user.click(screen.getByRole('button', { name: 'Test and runs of reject_executables v2' }));
		const second = screen.getByRole('region', { name: 'reject_executables v2' });
		expect((within(second).getByLabelText('Sample file') as HTMLInputElement).files).toHaveLength(0);
		expect(within(second).getByRole('button', { name: 'Run test' })).toBeDisabled();
	});

	it('shows a rejection reason from a test run', async () => {
		const { api, vm, user } = setup();
		await api.upload('reject_executables', new Blob([WASM]));
		api.testResult = { preCommit: { outcome: 'rejected', reason: 'executables are not allowed', labels: [], annotations: [], logs: [], fuel: 1, durationMs: 1 } };
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'Test and runs of reject_executables v1' }));
		const panel = screen.getByRole('region', { name: 'reject_executables v1' });
		await user.upload(within(panel).getByLabelText('Sample file'), new File(['MZ'], 'setup.exe'));
		await user.click(within(panel).getByRole('button', { name: 'Run test' }));

		expect(within(panel).getByTestId('run-reason')).toHaveTextContent('executables are not allowed');
		expect(within(panel).queryByRole('region', { name: 'After commit' })).toBeNull();
	});

	it('binds a version, enables it, and rolls back to an earlier version', async () => {
		const { api, vm, user } = setup();
		const v1 = await api.upload('reject_executables', new Blob([WASM]));
		const v2 = await api.upload('reject_executables', new Blob([WASM]));
		await renderOpened(vm);

		await user.click(screen.getByRole('button', { name: 'New binding' }));
		const form = screen.getByRole('form', { name: 'New binding' });
		await user.selectOptions(within(form).getByLabelText('Component version'), v2.id);
		await user.selectOptions(within(form).getByLabelText('Trigger'), 'post_commit');
		expect(within(form).queryByLabelText(/fail open/)).toBeNull();
		await user.selectOptions(within(form).getByLabelText('Trigger'), 'pre_commit');
		expect(within(form).getByLabelText(/fail open/)).toBeInTheDocument();
		await user.click(within(form).getByRole('button', { name: 'Create binding' }));

		const row = screen.getByTestId('hook-binding');
		expect(row).toHaveTextContent('reject_executables v2');
		expect(row).toHaveTextContent('Disabled');
		expect(row).toHaveTextContent('Every upload');

		await user.click(within(row).getByRole('button', { name: 'Enable reject_executables v2' }));
		expect(api.bound[0]!.enabled).toBe(true);
		expect(screen.getByTestId('hook-binding')).toHaveTextContent('Enabled');

		await user.selectOptions(within(screen.getByTestId('hook-binding')).getByLabelText('Other version of reject_executables v2'), v1.id);
		await user.click(within(screen.getByTestId('hook-binding')).getByRole('button', { name: 'Use this version' }));
		expect(api.bound[0]!.componentId).toBe(v1.id);
		expect(screen.getByTestId('hook-binding')).toHaveTextContent('reject_executables v1');
	});

	it('edits a binding and removes it after a confirmation', async () => {
		const { api, vm, user } = setup();
		const v1 = await api.upload('pdf_text', new Blob([WASM]));
		await api.createBinding({ componentId: v1.id, trigger: 'post_commit' });
		await renderOpened(vm);

		const row = screen.getByTestId('hook-binding');
		await user.click(within(row).getByRole('button', { name: 'Edit pdf_text v1' }));
		const form = within(row).getByRole('form', { name: 'Edit binding' });
		expect(within(form).queryByLabelText(/fail open/)).toBeNull();
		await user.type(within(form).getByLabelText('MIME types'), 'application/pdf');
		await user.type(within(form).getByLabelText('Largest size (bytes)'), '1000');
		await user.click(within(form).getByRole('button', { name: 'Save' }));
		expect(api.bound[0]!.filter).toMatchObject({ mimeTypes: ['application/pdf'], maxSize: 1000 });
		expect(screen.getByTestId('hook-binding')).toHaveTextContent('application/pdf');

		await user.click(within(screen.getByTestId('hook-binding')).getByRole('button', { name: 'Remove pdf_text v1' }));
		await user.click(within(screen.getByRole('alertdialog', { name: 'Remove binding' })).getByRole('button', { name: 'Remove' }));
		expect(api.bound).toHaveLength(0);
		expect(screen.getByText('No bindings: no hook runs on uploads.')).toBeInTheDocument();
	});
});
