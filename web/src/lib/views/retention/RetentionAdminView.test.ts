/** @vitest-environment jsdom */
import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FakeDriveApi } from '$lib/models/drive/FakeDriveApi';
import { FakeLegalHoldsApi } from '$lib/models/legalHolds/FakeLegalHoldsApi';
import { ADMIN_LEGAL_HOLD } from '$lib/models/legalHolds/types';
import { FakeRetentionApi } from '$lib/models/retention/FakeRetentionApi';
import { ADMIN_RETENTION } from '$lib/models/retention/types';
import { FakeTimers } from '$lib/testing/fakeTimers';
import { RetentionAdminVM } from '$lib/viewmodels/retention/RetentionAdminVM.svelte';
import RetentionAdminView from './RetentionAdminView.svelte';

const FOLDER = '0197a000-0000-7000-8000-000000000002';

async function setup(...permissions: string[]) {
	const retention = new FakeRetentionApi();
	const legalHolds = new FakeLegalHoldsApi();
	legalHolds.nodes.set(FOLDER, 'folder');
	const vm = new RetentionAdminVM({
		retention,
		legalHolds,
		files: new FakeDriveApi(),
		permissions: async () => permissions,
		timers: new FakeTimers()
	});
	await vm.open();
	render(RetentionAdminView, { vm });
	return { retention, legalHolds, vm };
}

const button = (name: string | RegExp) => screen.getByRole('button', { name });

describe('RetentionAdminView', () => {
	it('shows each half only with its permission', async () => {
		await setup(ADMIN_RETENTION);
		expect(screen.getByRole('region', { name: 'Policies' })).toBeInTheDocument();
		expect(screen.queryByRole('region', { name: 'Legal holds' })).toBeNull();
		expect(document.body.textContent).not.toMatch(/legal/i);
	});

	it('shows the not-authorized page without either permission', async () => {
		await setup('drive.admin.quotas');
		expect(screen.getByRole('status', { name: 'Not authorized' })).toBeInTheDocument();
		expect(screen.queryByRole('region', { name: 'Policies' })).toBeNull();
	});

	it('shortens the trash period through the preview, then cancels the waiting change', async () => {
		const { retention } = await setup(ADMIN_RETENTION);
		const row = screen.getByTestId('policy');
		expect(row).toHaveTextContent('30 days');
		expect(row).toHaveTextContent('Installation default');

		await userEvent.click(button('Change the policy of Organization'));
		await userEvent.selectOptions(screen.getByLabelText('Trash period'), 'set');
		await userEvent.type(screen.getByLabelText('Trash period: days'), '7');
		await userEvent.click(button('Preview change'));

		const preview = await screen.findByRole('region', { name: 'Preview of the change' });
		expect(preview).toHaveTextContent('This change can delete content sooner.');
		expect(preview).toHaveTextContent('up to 12 trashed items (3.0 MB) and 40 old versions (5.0 GB) would be due');
		await userEvent.click(button('Confirm change'));

		expect(await screen.findByTestId('policy-pending')).toHaveTextContent('Trash period: 7 days');
		expect(retention.sent[0]!.rules).toEqual({ trashDays: 7, versionKeepLast: null, versionKeepDays: null });
		await userEvent.click(button('Cancel the waiting change of Organization'));
		expect(await screen.findByText('Change cancelled. The current rules stay.')).toBeInTheDocument();
		expect(screen.queryByTestId('policy-pending')).toBeNull();
	});

	it('places a hold, warns about content already gone, shows targets by ID and lifts it', async () => {
		const { legalHolds } = await setup(ADMIN_LEGAL_HOLD);
		legalHolds.deleting.add(FOLDER);
		await userEvent.click(button('Place a hold'));
		await userEvent.type(screen.getByLabelText('Name'), 'Case 7');
		await userEvent.type(screen.getByLabelText('Reason'), 'litigation');
		await userEvent.type(screen.getByLabelText('ID'), `${FOLDER}{Enter}`);
		expect(screen.getByTestId('draft-target')).toHaveTextContent(`File or folder ${FOLDER}`);
		expect(screen.getByText(/does not cover comments, annotations, labels or metadata/)).toBeInTheDocument();
		await userEvent.click(button('Place hold'));

		const warning = await screen.findByRole('alert');
		expect(warning).toHaveTextContent('Some content is already gone.');
		expect(warning).toHaveTextContent(`Folder ${FOLDER}`);
		expect(screen.getByTestId('hold')).toHaveTextContent('1 target');

		await userEvent.click(button('Show the targets of Case 7'));
		const targets = screen.getByRole('dialog', { name: 'Targets of Case 7' });
		expect(await within(targets).findByTestId('held-target')).toHaveTextContent(`Folder ${FOLDER}`);
		expect(within(targets).queryByRole('link')).toBeNull();
		await userEvent.click(within(targets).getByRole('button', { name: 'Close' }));

		await userEvent.click(button('Lift Case 7'));
		await userEvent.type(screen.getByLabelText('Reason'), 'settled');
		expect(button('Lift hold')).toBeDisabled();
		await userEvent.type(screen.getByLabelText(/Type the hold's name/), 'Case 7');
		await userEvent.click(button('Lift hold'));
		expect(await screen.findByText(/Hold “Case 7” lifted/)).toBeInTheDocument();
		expect(screen.getByText('No active holds.')).toBeInTheDocument();
	});
});
