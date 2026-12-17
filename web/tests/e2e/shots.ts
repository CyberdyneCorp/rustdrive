import type { Page } from '@playwright/test';
import { resolve } from 'node:path';

/** README screenshots: with `WEB_SHOTS_DIR` set, the specs that call `shoot` save them there. */
const SHOTS = process.env.WEB_SHOTS_DIR;

/** The `deviceScaleFactor` of a spec that takes screenshots. */
export const SHOT_SCALE = SHOTS ? 2 : 1;

/** Saves the page as `name`, with a presentable name in the session bar (the fake user's name is an XSS probe). */
export async function shoot(page: Page, name: string, fullPage = false): Promise<void> {
	if (!SHOTS) return;
	await page.evaluate(() => {
		for (const node of document.querySelectorAll('.session-bar *')) {
			if (node.children.length > 0 || !node.textContent) continue;
			if (node.textContent.length > 20) node.textContent = 'Ada Lovelace';
			else if (node.textContent === '<S') node.textContent = 'AL';
		}
	});
	await page.screenshot({ path: resolve(SHOTS, name), fullPage });
}
