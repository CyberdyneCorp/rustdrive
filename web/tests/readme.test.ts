import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const readme = readFileSync(new URL('../README.md', import.meta.url), 'utf8');
const workflow = readFileSync(new URL('../../.github/workflows/web.yml', import.meta.url), 'utf8');

/** Shell plumbing in multi-line `run:` scripts that is not a command CI runs (the stack gate). */
const PLUMBING = /^(if|else|fi|echo)\b/;

const RUN = /^(\s*)(?:- )?run: (.*)$/;

/** The lines of the `run: |` block that starts after line `start` and is indented past `indent`. */
function blockLines(lines: string[], start: number, indent: number): string[] {
	const block: string[] = [];
	for (const line of lines.slice(start + 1)) {
		if (line.trim() !== '' && line.search(/\S/) <= indent) break;
		block.push(line.trim());
	}
	return block;
}

/** Every command the workflow runs: single-line `run:` steps and each line of `run: |` scripts. */
function workflowCommands(yaml: string): string[] {
	const lines = yaml.split('\n');
	const commands = lines.flatMap((line, index) => {
		const match = RUN.exec(line);
		if (!match) return [];
		const value = match[2]!;
		return /^[|>]/.test(value) ? blockLines(lines, index, match[1]!.length) : [value.trim()];
	});
	const kept = commands.filter((command) => command !== '' && !command.startsWith('#') && !PLUMBING.test(command));
	return [...new Set(kept)];
}

describe('web/README.md', () => {
	it('finds the commands of the workflow, including multi-line scripts', () => {
		const yaml = [
			'steps:',
			'  - run: npm ci',
			'  - name: x',
			'    run: npm test',
			'  - run: |',
			'      # a comment',
			'      if [ -n "$X" ]; then',
			'        echo hi',
			'      fi',
			'      docker compose up',
			'',
			'      make it',
			'  - run: npm ci'
		].join('\n');
		expect(workflowCommands(yaml)).toEqual(['npm ci', 'npm test', 'docker compose up', 'make it']);
		expect(workflowCommands(workflow)).toEqual(
			expect.arrayContaining(['npm ci', 'npm run check', 'npx playwright test', 'npm run test:stack'])
		);
	});

	it.each(workflowCommands(workflow))('lists `%s`, which .github/workflows/web.yml runs', (command) => {
		expect(readme).toContain(`\`${command}\``);
	});
});
