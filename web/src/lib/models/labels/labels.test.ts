import { describe, expect, it } from 'vitest';
import { FakeLabelsApi } from './FakeLabelsApi';
import { isLabelColor, isLabelName } from './types';

describe('label names and colors', () => {
	it('allows letters, digits, - and _ up to 64 characters, and #rrggbb colors', () => {
		expect(isLabelName('finance')).toBe(true);
		expect(isLabelName('Q4_board-pack')).toBe(true);
		expect(isLabelName('a'.repeat(65))).toBe(false);
		expect(isLabelName('with space')).toBe(false);
		expect(isLabelName('')).toBe(false);
		expect(isLabelColor('#2e7d32')).toBe(true);
		expect(isLabelColor('green')).toBe(false);
	});
});

describe('FakeLabelsApi', () => {
	it('creates labels unique by name case-insensitively', async () => {
		const api = new FakeLabelsApi();
		api.role = 'member';
		await api.createLabel({ name: 'finance', color: '#2e7d32' });

		await expect(api.createLabel({ name: 'Finance', color: '#000000' })).rejects.toMatchObject({
			status: 409,
			problem: { code: 'name_conflict' }
		});
		expect((await api.listLabels()).map((l) => l.name)).toEqual(['finance']);
	});

	it('limits the catalog by role', async () => {
		const api = new FakeLabelsApi();
		const label = await api.createLabel({ name: 'finance', color: '#2e7d32' });
		api.role = 'member';
		await expect(api.updateLabel(label.id, { color: '#ffffff' })).rejects.toMatchObject({ status: 403 });
		await expect(api.deleteLabel(label.id)).rejects.toMatchObject({ status: 403 });
		api.role = 'guest';
		await expect(api.createLabel({ name: 'legal', color: '#000000' })).rejects.toMatchObject({ status: 403 });
	});

	it('attaches and detaches by name with write access; deleting a label detaches it', async () => {
		const api = new FakeLabelsApi();
		const label = await api.createLabel({ name: 'finance', color: '#2e7d32' });
		api.addFile('f');

		await api.attachLabel('f', 'FINANCE');
		expect(await api.labelsOf('f')).toEqual([label]);
		await expect(api.attachLabel('f', 'unknown')).rejects.toMatchObject({ status: 404 });
		api.readOnly.add('f');
		await expect(api.detachLabel('f', 'finance')).rejects.toMatchObject({ status: 403 });
		api.readOnly.delete('f');
		await api.deleteLabel(label.id);
		expect(await api.labelsOf('f')).toEqual([]);
	});
});
