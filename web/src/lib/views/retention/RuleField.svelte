<script lang="ts">
	import type { RuleDraft } from '$lib/viewmodels/retention/policyDraft';

	/** One rule of a policy: inherited, a number, or (where `forever` is offered) forever. */
	interface Props {
		rule: RuleDraft;
		label: string;
		/** What the number counts, shown above its field: "days", "versions". */
		unit: string;
		inheritLabel: string;
		forever?: boolean;
	}

	let { rule = $bindable(), label, unit, inheritLabel, forever = false }: Props = $props();
</script>

<div class="rule">
	<label>
		{label}
		<select bind:value={rule.mode}>
			<option value="inherit">{inheritLabel}</option>
			<option value="set">Set a number</option>
			{#if forever}<option value="forever">Forever</option>{/if}
		</select>
	</label>
	{#if rule.mode === 'set'}
		<label>
			{unit}
			<input type="text" inputmode="numeric" autocomplete="off" aria-label={`${label}: ${unit}`} bind:value={rule.value} />
		</label>
	{/if}
</div>

<style>
	.rule {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-3);
	}
	label {
		flex: 1 1 10rem;
	}
</style>
