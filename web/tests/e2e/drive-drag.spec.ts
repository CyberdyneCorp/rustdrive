import axe from 'axe-core';
import { expect, test, type Locator, type Page } from '@playwright/test';
import { ROOT, RoutedDrive } from './drive-routes.ts';

/** Dragging and right-click menus in the drive browser, with a real pointer, in the list and the grid. */

const contents = (page: Page) => page.getByRole('region', { name: 'Folder contents' });
const item = (page: Page, name: string) =>
	contents(page).locator('tbody tr, ul.grid > li').filter({ has: page.getByRole('checkbox', { name: `Select ${name}`, exact: true }) });
const moved = (page: Page) => page.getByRole('status').filter({ hasText: 'Moved' });

async function openDrive(page: Page, layout: string): Promise<RoutedDrive> {
	const drive = new RoutedDrive()
		.add('reports', 'Reports', 'folder')
		.add('old', 'Old', 'folder', 'reports')
		.add('report', 'report.pdf', 'file')
		.add('a', 'a.txt', 'file')
		.add('b', 'b.txt', 'file');
	await drive.serve(page);
	await page.goto('/drives/drive-e2e');
	await page.getByRole('button', { name: layout, exact: true }).click();
	await expect(item(page, 'report.pdf')).toBeVisible();
	return drive;
}

async function centre(locator: Locator): Promise<[number, number]> {
	const box = (await locator.boundingBox())!;
	return [box.x + box.width / 2, box.y + box.height / 2];
}

/** Presses on `handle`, for `hold` ms before moving, and moves over `target`, leaving the button down. */
async function dragOver(page: Page, handle: Locator, target: Locator, hold = 0): Promise<void> {
	await page.mouse.move(...(await centre(handle)));
	await page.mouse.down();
	await page.waitForTimeout(hold);
	const [x, y] = await centre(target);
	await page.mouse.move(x - 5, y, { steps: 6 });
	await page.mouse.move(x, y);
}

/** What the uploads started by the page say about themselves: file name to target folder. */
function uploadTargets(page: Page): Record<string, string> {
	const targets: Record<string, string> = {};
	page.on('request', (request) => {
		if (request.method() !== 'POST' || !request.url().endsWith('/v1/uploads')) return;
		const pairs = (request.headers()['upload-metadata'] ?? '').split(',').map((pair) => pair.split(' '));
		const metadata = Object.fromEntries(pairs.map(([key, value]) => [key, Buffer.from(value ?? '', 'base64').toString()]));
		targets[metadata.name] = metadata.parentId;
	});
	return targets;
}

for (const layout of ['List', 'Grid']) {
	test(`${layout}: a file dragged by its name moves into a folder, and Undo brings it back`, async ({ page }) => {
		const drive = await openDrive(page, layout);
		const reports = item(page, 'Reports');

		await dragOver(page, item(page, 'report.pdf').getByRole('link'), reports);
		await expect(reports).toHaveAttribute('data-drop-over', '');
		await expect(page.locator('[data-drop-over]')).toHaveCount(1);
		await page.mouse.up();

		await expect(moved(page)).toContainText('Moved report.pdf to Reports.');
		await expect(item(page, 'report.pdf')).toHaveCount(0);
		await expect(page.locator('[data-drop-over]')).toHaveCount(0);
		expect(drive.names('reports')).toEqual(['Old', 'report.pdf']);
		await expect(page).toHaveURL(/\/drives\/drive-e2e$/);

		await moved(page).getByRole('button', { name: 'Undo' }).click();
		await expect(item(page, 'report.pdf')).toBeVisible();
		await expect(moved(page)).toHaveCount(0);
		expect(drive.names('reports')).toEqual(['Old']);
	});

	test(`${layout}: dragging a selected item moves the selection`, async ({ page }) => {
		const drive = await openDrive(page, layout);
		for (const name of ['report.pdf', 'a.txt', 'b.txt']) await page.getByRole('checkbox', { name: `Select ${name}` }).check();

		await dragOver(page, item(page, 'a.txt').getByText(/KB/), item(page, 'Reports'));
		await page.mouse.up();

		await expect(moved(page)).toContainText('Moved 3 items to Reports.');
		expect(drive.names('reports')).toEqual(['Old', 'a.txt', 'b.txt', 'report.pdf']);
		expect(drive.names(ROOT)).toEqual(['Reports']);
	});

	test(`${layout}: a desktop file dropped on a folder is uploaded into it, one beside it into the open folder`, async ({ page }) => {
		await openDrive(page, layout);
		const targets = uploadTargets(page);
		// The browser gives scripts no way to start a desktop drag: the events carry a real DataTransfer.
		const drop = async (target: Locator, name: string) => {
			const dataTransfer = await page.evaluateHandle((fileName) => {
				const data = new DataTransfer();
				data.items.add(new File(['x'], fileName, { type: 'text/plain' }));
				return data;
			}, name);
			await target.dispatchEvent('dragover', { dataTransfer });
			await expect(page.locator('[data-drop-over]')).toHaveCount(1);
			await target.dispatchEvent('drop', { dataTransfer });
			await expect(page.getByTestId('upload-entry').filter({ hasText: name })).toContainText('Done');
		};

		await drop(item(page, 'Reports'), `into-${layout}.txt`);
		await drop(item(page, 'a.txt'), `beside-${layout}.txt`);

		expect(targets).toEqual({ [`into-${layout}.txt`]: 'reports', [`beside-${layout}.txt`]: ROOT });
	});

	test(`${layout}: right-click renames an item and trashes a selection`, async ({ page }) => {
		const drive = await openDrive(page, layout);

		await item(page, 'report.pdf').click({ button: 'right' });
		await page.getByRole('menu', { name: 'Actions for report.pdf' }).getByRole('menuitem', { name: 'Rename' }).click();
		await page.getByLabel('New name').fill('summary.pdf');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect(item(page, 'summary.pdf')).toBeVisible();

		for (const name of ['a.txt', 'b.txt']) await page.getByRole('checkbox', { name: `Select ${name}` }).check();
		await item(page, 'a.txt').click({ button: 'right' });
		await page.getByRole('menu', { name: 'Actions for 2 selected items' }).getByRole('menuitem', { name: 'Trash' }).click();
		await expect(item(page, 'a.txt')).toHaveCount(0);
		expect(drive.names(ROOT, true)).toEqual(['a.txt', 'b.txt']);
		expect(drive.names(ROOT)).toEqual(['Reports', 'summary.pdf']);
	});

	test(`${layout}: Shift+F10 opens the menu at the focused item, Escape goes back to it`, async ({ page }) => {
		await openDrive(page, layout);
		const name = item(page, 'report.pdf').getByRole('link');
		await name.focus();
		await page.keyboard.press('Shift+F10');

		const menu = page.getByRole('menu', { name: 'Actions for report.pdf' });
		await expect(menu.getByRole('menuitem', { name: 'Open' })).toBeFocused();
		const [link, box] = [(await name.boundingBox())!, (await menu.boundingBox())!];
		expect(Math.abs(box.x - link.x)).toBeLessThan(2);

		await page.keyboard.press('Escape');
		await expect(menu).toHaveCount(0);
		await expect(name).toBeFocused();
	});
}

test('the sidebar tree opens under a resting drag and takes the drop', async ({ page }) => {
	const drive = await openDrive(page, 'List');
	const tree = page.getByRole('navigation', { name: 'Folders' });
	await tree.getByRole('button', { name: 'Expand E2E Drive' }).click();

	const reports = tree.getByRole('link', { name: 'Reports' });
	await dragOver(page, item(page, 'a.txt').getByRole('link'), reports);
	await expect(tree.locator('[data-drop-over]')).toContainText('Reports');
	const old = tree.getByRole('link', { name: 'Old' });
	await expect(old).toBeVisible();
	await page.mouse.move(...(await centre(old)), { steps: 4 });
	await page.mouse.up();

	await expect(moved(page)).toContainText('Moved a.txt to Old.');
	expect(drive.names('old')).toEqual(['a.txt']);
});

test('the moved message and its Undo stay when the target folder is opened', async ({ page }) => {
	const drive = await openDrive(page, 'List');
	await dragOver(page, item(page, 'a.txt').getByRole('link'), item(page, 'Reports'));
	await page.mouse.up();
	await expect(moved(page)).toBeVisible();

	await item(page, 'Reports').getByRole('link').click();
	await expect(item(page, 'a.txt')).toBeVisible();
	await moved(page).getByRole('button', { name: 'Undo' }).click();
	await expect(item(page, 'a.txt')).toHaveCount(0);
	expect(drive.names(ROOT)).toContain('a.txt');
});

test('a folder dropped on itself and dragged text do nothing', async ({ page }) => {
	const drive = await openDrive(page, 'List');
	const targets = uploadTargets(page);
	const reports = item(page, 'Reports');

	await dragOver(page, reports.getByRole('link'), reports.getByText('—'));
	await expect(page.locator('[data-drop-over]')).toHaveCount(0);
	await page.mouse.up();

	const heading = page.getByRole('navigation', { name: 'Breadcrumbs' }).getByText('E2E Drive');
	await heading.selectText();
	const dragged = page.evaluate(
		() => new Promise((resolve) => window.addEventListener('dragover', (event) => resolve([...event.dataTransfer!.types]), { once: true }))
	);
	// macOS drags selected text only after a short press; without it the mouse selects anew.
	await dragOver(page, heading, reports, 400);
	expect(await dragged).toContain('text/plain');
	await expect(page.locator('[data-drop-over]')).toHaveCount(0);
	await page.mouse.up();

	await expect(page.getByTestId('upload-entry')).toHaveCount(0);
	expect(targets).toEqual({});
	expect(drive.names(ROOT)).toEqual(['Reports', 'a.txt', 'b.txt', 'report.pdf']);
});

for (const colorScheme of ['light', 'dark'] as const) {
	test(`the menus and the moved message are accessible in the ${colorScheme} theme, contrast included`, async ({ page }) => {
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

		await item(page, 'report.pdf').click({ button: 'right' });
		await expect(page.getByRole('menu')).toBeVisible();
		expect(await violations('[role="menu"]')).toEqual([]);
		await page.keyboard.press('Escape');

		await dragOver(page, item(page, 'a.txt').getByRole('link'), item(page, 'Reports'));
		await page.mouse.up();
		await expect(moved(page)).toBeVisible();
		expect(await violations('.toast')).toEqual([]);
	});
}

test('menus stay inside the window at its corner', async ({ page }) => {
	await page.setViewportSize({ width: 900, height: 420 });
	await openDrive(page, 'List');
	const inside = async (menu: Locator) => {
		const box = (await menu.boundingBox())!;
		expect(box.x).toBeGreaterThanOrEqual(0);
		expect(box.y).toBeGreaterThanOrEqual(0);
		expect(box.x + box.width).toBeLessThanOrEqual(900);
		expect(box.y + box.height).toBeLessThanOrEqual(420);
	};
	const row = item(page, 'report.pdf');
	await row.scrollIntoViewIfNeeded();
	const box = (await row.boundingBox())!;
	await row.click({ button: 'right', position: { x: box.width - 4, y: box.height - 4 } });
	await inside(page.getByRole('menu'));
	await page.keyboard.press('Escape');
	await page.getByRole('button', { name: 'More actions for report.pdf' }).click();
	await inside(page.getByRole('menu'));
});

test("Shift with a right-click leaves the browser's own menu", async ({ page }) => {
	await openDrive(page, 'List');
	const prevented = page.evaluate(
		() => new Promise((resolve) => window.addEventListener('contextmenu', (event) => resolve(event.defaultPrevented), { once: true }))
	);
	await item(page, 'report.pdf').click({ button: 'right', modifiers: ['Shift'] });
	expect(await prevented).toBe(false);
	await expect(page.getByRole('menu')).toHaveCount(0);
});
