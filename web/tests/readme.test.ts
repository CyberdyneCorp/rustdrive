import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const readme = readFileSync(new URL('../README.md', import.meta.url), 'utf8');
const workflow = readFileSync(new URL('../../.github/workflows/web.yml', import.meta.url), 'utf8');

/** Every single-line `run:` step of the workflow (multi-line `run: |` scripts are not included). */
function singleLineRuns(yaml: string): string[] {
	const runs = [...yaml.matchAll(/^\s*(?:- )?run: (?![|>])(.+)$/gm)].map((match) => match[1]!.trim());
	return [...new Set(runs)];
}

describe('web/README.md', () => {
	it('finds the commands of the workflow', () => {
		expect(singleLineRuns('steps:\n  - run: npm ci\n  - name: x\n    run: npm test\n  - run: |\n      echo hi\n')).toEqual([
			'npm ci',
			'npm test'
		]);
		expect(singleLineRuns(workflow)).toEqual(expect.arrayContaining(['npm ci', 'npm run check', 'npx playwright test']));
	});

	it.each(singleLineRuns(workflow))('lists `%s`, which .github/workflows/web.yml runs', (command) => {
		expect(readme).toContain(`\`${command}\``);
	});
});
