import axe from 'axe-core';
import { expect, test, type Locator, type Page } from '@playwright/test';
import { ROOT, RoutedDrive } from './drive-routes.ts';

/** Range selection and keyboard shortcuts in the drive browser, with a real pointer and real keys. */

const FILES = ['a.txt', 'b.txt', 'c.txt', 'd.txt', 'e.txt', 'f.txt', 'g.txt'];
const contents = (page: Page) => page.getByRole('region', { name: 'Folder contents' });
const box = (page: Page, name: string) => page.getByRole('checkbox', { name: `Select ${name}`, exact: true });
const item = (page: Page, name: string) => contents(page).locator('tbody tr, ul.grid > li').filter({ has: box(page, name) });
const link = (page: Page, name: string) => item(page, name).getByRole('link');
/** The free part of an item: its size. */
const free = (page: Page, name: string) => item(page, name).getByText(/KB/);
const moved = (page: Page) => page.getByRole('status').filter({ hasText: 'Moved' });

async function openDrive(page: Page, layout: string): Promise<RoutedDrive> {
	const drive = new RoutedDrive().add('reports', 'Reports', 'folder');
	for (const name of FILES) drive.add(name[0]!, name, 'file');
	await drive.serve(page);
	await page.goto('/drives/drive-e2e');
	await page.getByRole('button', { name: layout, exact: true }).click();
	await expect(item(page, 'a.txt')).toBeVisible();
	return drive;
}

/** Exactly these items are selected, by their boxes and by the bar. */
async function expectSelected(page: Page, names: string[]): Promise<void> {
	for (const name of FILES) await expect(box(page, name)).toBeChecked({ checked: names.includes(name) });
	await expect(page.getByText(`${names.length} selected`)).toHaveCount(names.length > 0 ? 1 : 0);
}

async function dragTo(page: Page, from: Locator, to: Locator): Promise<void> {
	const centre = async (locator: Locator) => {
		const { x, y, width, height } = (await locator.boundingBox())!;
		return [x + width / 2, y + height / 2] as const;
	};
	await page.mouse.move(...(await centre(from)));
	await page.mouse.down();
	const [x, y] = await centre(to);
	await page.mouse.move(x - 5, y, { steps: 6 });
	await page.mouse.move(x, y);
	await page.mouse.up();
}

test('a double-click selects one item, though the selection bar moves the list', async ({ page }) => {
	await openDrive(page, 'List');
	const { x, y, width, height } = (await free(page, 'b.txt').boundingBox())!;
	await page.mouse.dblclick(x + width / 2, y + height / 2);
	await expectSelected(page, ['b.txt']);
});

for (const layout of ['List', 'Grid']) {
	test(`${layout}: Shift-click selects a range, which is dragged as one`, async ({ page, context }) => {
		const drive = await openDrive(page, layout);
		await free(page, 'b.txt').click();
		await expectSelected(page, ['b.txt']);
		await free(page, 'e.txt').click({ modifiers: ['Shift'] });
		await expectSelected(page, ['b.txt', 'c.txt', 'd.txt', 'e.txt']);
		await link(page, 'c.txt').click({ modifiers: ['Shift'] });
		await expectSelected(page, ['b.txt', 'c.txt']);
		// The box is ticked already: it must stay so, though the browser flips it.
		await box(page, 'c.txt').click({ modifiers: ['Shift'] });
		await box(page, 'd.txt').click({ modifiers: ['Shift'] });
		await expectSelected(page, ['b.txt', 'c.txt', 'd.txt']);
		expect(await page.evaluate(() => getSelection()!.toString())).toBe('');
		expect(context.pages()).toHaveLength(1);

		// A drag that goes nowhere is no click.
		await dragTo(page, free(page, 'c.txt'), free(page, 'f.txt'));
		await expectSelected(page, ['b.txt', 'c.txt', 'd.txt']);

		await dragTo(page, free(page, 'c.txt'), item(page, 'Reports'));
		await expect(moved(page)).toContainText('Moved 3 items to Reports.');
		expect(drive.names('reports')).toEqual(['b.txt', 'c.txt', 'd.txt']);
	});

	test(`${layout}: Ctrl/Cmd-click adds and removes, a name still opens`, async ({ page, context }) => {
		await openDrive(page, layout);
		await free(page, 'a.txt').click();
		await free(page, 'd.txt').click({ modifiers: ['ControlOrMeta'] });
		await expectSelected(page, ['a.txt', 'd.txt']);
		await free(page, 'a.txt').click({ modifiers: ['ControlOrMeta'] });
		await expectSelected(page, ['d.txt']);

		const [tab] = await Promise.all([context.waitForEvent('page'), link(page, 'b.txt').click({ modifiers: ['ControlOrMeta'] })]);
		await tab.close();
		await expectSelected(page, ['d.txt']);
		await link(page, 'Reports').click();
		await expect(page).toHaveURL(/\/folders\/reports$/);
	});

	test(`${layout}: selecting the first item leaves the items where they are`, async ({ page }) => {
		await openDrive(page, layout);
		await expect(contents(page).getByText('8 items', { exact: true })).toBeVisible();
		const before = await item(page, 'c.txt').boundingBox();
		await free(page, 'c.txt').click();
		await expect(contents(page).getByText('1 selected')).toBeVisible();
		expect(await item(page, 'c.txt').boundingBox()).toEqual(before);
	});

	test(`${layout}: arrows move, with Shift they select, Ctrl/Cmd+A and Escape`, async ({ page }) => {
		await openDrive(page, layout);
		const forward = layout === 'List' ? 'ArrowDown' : 'ArrowRight';
		await page.keyboard.press('Home');
		await expect(link(page, 'Reports')).toBeFocused();
		await page.keyboard.press(forward);
		await expect(link(page, 'a.txt')).toBeFocused();
		await expectSelected(page, []);
		await free(page, 'a.txt').click();
		await page.keyboard.press(`Shift+${forward}`);
		await page.keyboard.press(`Shift+${forward}`);
		await expectSelected(page, ['a.txt', 'b.txt', 'c.txt']);
		await expect(link(page, 'c.txt')).toBeFocused();
		await page.keyboard.press('ControlOrMeta+a');
		await expect(page.getByText('8 selected')).toBeVisible();
		await page.keyboard.press('Escape');
		await expectSelected(page, []);
		await page.keyboard.press('End');
		await expect(link(page, 'g.txt')).toBeFocused();
		await expect(link(page, 'g.txt')).toBeInViewport();
	});

	test(`${layout}: Delete trashes the selection, and Undo restores it`, async ({ page }) => {
		const drive = await openDrive(page, layout);
		await free(page, 'b.txt').click();
		await free(page, 'd.txt').click({ modifiers: ['Shift'] });
		await page.keyboard.press('Delete');
		await expect(moved(page)).toContainText('Moved 3 items to the trash.');
		expect(drive.names(ROOT, true)).toEqual(['b.txt', 'c.txt', 'd.txt']);
		await expect(link(page, 'e.txt')).toBeFocused();

		await moved(page).getByRole('button', { name: 'Undo' }).click();
		await expect(item(page, 'c.txt')).toBeVisible();
		await expect(moved(page)).toHaveCount(0);
		expect(drive.names(ROOT, true)).toEqual([]);
		await expect(contents(page)).toBeFocused();
	});

	test(`${layout}: F2 renames, and typing in the form stays in it`, async ({ page }) => {
		const drive = await openDrive(page, layout);
		await box(page, 'a.txt').check();
		await link(page, 'b.txt').focus();
		await page.keyboard.press('F2');
		const field = page.getByLabel('New name');
		await expect(field).toBeFocused();
		await page.keyboard.type('zeta');
		await expect(field).toHaveValue('zeta.txt');
		await page.keyboard.press('Home');
		await page.keyboard.press('Delete');
		await expect(field).toHaveValue('eta.txt');
		await page.keyboard.press('ArrowRight');
		await page.keyboard.press('ControlOrMeta+a');
		await page.keyboard.type('zoo.txt');
		await expect(field).toHaveValue('zoo.txt');
		await expectSelected(page, ['a.txt']);
		await page.keyboard.press('Enter');
		await expect(link(page, 'zoo.txt')).toBeFocused();
		expect(drive.names(ROOT, true)).toEqual([]);
		expect(drive.names(ROOT)).toContain('zoo.txt');
	});
}

test('Grid: Down and Up go to the tile below and above', async ({ page }) => {
	await openDrive(page, 'Grid');
	const place = async (name: string) => (await item(page, name).boundingBox())!;
	await link(page, 'Reports').focus();
	await page.keyboard.press('ArrowDown');
	const focused = contents(page).locator('li').filter({ has: page.locator('a:focus') });
	const [first, below] = [await place('Reports'), (await focused.boundingBox())!];
	expect(below.x).toBeCloseTo(first.x, 0);
	expect(below.y).toBeGreaterThan(first.y);
	await page.keyboard.press('ArrowUp');
	await expect(link(page, 'Reports')).toBeFocused();
});

test('an item focused with the keys is not under the top bar', async ({ page }) => {
	await page.setViewportSize({ width: 1000, height: 400 });
	await openDrive(page, 'List');
	await page.keyboard.press('End');
	await expect(link(page, 'g.txt')).toBeInViewport();
	for (let i = 0; i < 4; i += 1) await page.keyboard.press('ArrowUp');
	const name = (await link(page, 'c.txt').boundingBox())!;
	const bar = (await page.locator('.topbar').boundingBox())!;
	await expect(link(page, 'c.txt')).toBeFocused();
	expect(name.y).toBeGreaterThanOrEqual(bar.y + bar.height);
});

for (const colorScheme of ['light', 'dark'] as const) {
	test(`the shortcuts and the keys in the menus are accessible in the ${colorScheme} theme, contrast included`, async ({ page }) => {
		await page.emulateMedia({ colorScheme });
		await openDrive(page, 'List');
		await page.evaluate(axe.source);
		const violations = (selector: string) =>
			page.evaluate(async (root) => {
				// Text still fading in would fail the contrast rule.
				document.getAnimations().forEach((animation) => animation.finish());
				const { axe: loaded } = window as unknown as { axe: typeof axe };
				return (await loaded.run(root)).violations.map(({ id, nodes }) => `${id}: ${nodes[0]?.html}`);
			}, selector);

		await item(page, 'a.txt').click({ button: 'right' });
		await expect(page.getByRole('menuitem', { name: 'Rename' })).toContainText('F2');
		expect(await violations('[role="menu"]')).toEqual([]);
		await page.keyboard.press('Escape');

		const button = page.getByRole('button', { name: 'Keyboard shortcuts' });
		await button.click();
		await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toBeVisible();
		expect(await violations('dialog')).toEqual([]);
		await page.keyboard.press('Delete');
		await page.keyboard.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);
		await expect(button).toBeFocused();
	});
}
