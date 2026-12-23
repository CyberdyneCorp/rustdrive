<script lang="ts">
	import Dialog from '../ui/Dialog.svelte';
	import { isMac } from './shortcuts';

	/** The keyboard shortcuts of the drive browser (web-selection-and-shortcuts K7). */
	let { onClose }: { onClose: () => void } = $props();

	const mac = isMac();
	const command = mac ? 'Cmd' : 'Ctrl';

	/** Each shortcut with the ways to press it; the parts of one are pressed together. */
	const GROUPS: Array<{ title: string; shortcuts: Array<{ what: string; keys: string[][] }> }> = [
		{
			title: 'Move and open',
			shortcuts: [
				{ what: 'Go to another item', keys: [['Arrow keys']] },
				{ what: 'Go to the first or last item', keys: [['Home'], ['End']] },
				{ what: 'Open the item', keys: [['Enter']] },
				{ what: "Show the item's menu", keys: [['Shift', 'F10']] }
			]
		},
		{
			title: 'Select',
			shortcuts: [
				{ what: 'Extend the selection', keys: [['Shift', 'Arrow keys'], ['Shift', 'Home'], ['Shift', 'End']] },
				{ what: 'Select everything up to an item', keys: [['Shift', 'Click']] },
				{ what: 'Add or remove an item', keys: [[command, 'Click']] },
				{ what: 'Select all listed items', keys: [[command, 'A']] },
				{ what: 'Clear the selection', keys: [['Esc']] }
			]
		},
		{
			title: 'Change',
			shortcuts: [
				{ what: 'Rename', keys: [['F2']] },
				{ what: 'Move to the trash', keys: mac ? [['Cmd', 'Backspace'], ['Delete']] : [['Delete']] }
			]
		}
	];
</script>

<Dialog title="Keyboard shortcuts" description="In search results, only the keys to move, open and rename work." {onClose}>
	{#each GROUPS as group (group.title)}
		<h3>{group.title}</h3>
		<dl>
			{#each group.shortcuts as { what, keys } (what)}
				<div class="shortcut">
					<dt>{what}</dt>
					<dd>
						{#each keys as parts, way (way)}
							{#if way > 0}<span class="or">or</span>{/if}
							<span class="keys">
								{#each parts as part, index (part)}{#if index > 0}+{/if}<kbd>{part}</kbd>{/each}
							</span>
						{/each}
					</dd>
				</div>
			{/each}
		</dl>
	{/each}
</Dialog>

<style>
	h3:first-of-type {
		margin-top: 0;
		padding-top: 0;
		border-top: none;
	}
	dl {
		margin: 0;
	}
	.shortcut {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-1) var(--space-4);
		padding: var(--space-1) 0;
	}
	dd {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2);
		margin: 0;
	}
	.or {
		font-size: var(--text-sm);
		color: var(--color-text-muted);
	}
	.keys {
		display: inline-flex;
		align-items: center;
		gap: var(--space-1);
		white-space: nowrap;
		color: var(--color-text-muted);
	}
	kbd {
		padding: 0.1em 0.45em;
		color: var(--color-text);
		background: var(--color-surface-muted);
		border: 1px solid var(--color-border-strong);
		border-radius: var(--radius-sm);
	}
</style>
