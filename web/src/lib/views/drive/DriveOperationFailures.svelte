<script lang="ts">
	import type { OperationFailure } from '$lib/viewmodels/drive/driveBatch';

	interface Props {
		failures: OperationFailure[];
		onDismiss: () => void;
	}

	let { failures, onDismiss }: Props = $props();

	const CONFLICT = 'name_conflict';
</script>

{#if failures.length > 0}
	<div class="failures" role="alert" data-testid="operation-failures">
		<ul>
			{#each failures as failure, index (index)}
				<li class:conflict={failure.error.code === CONFLICT}>
					<!-- User-controlled names: rendered as text only. -->
					<span class="name">{failure.name}</span>:
					{#if failure.error.code === CONFLICT}
						an item with this name already exists here. It was left unchanged.
					{:else}
						{failure.error.title}
					{/if}
				</li>
			{/each}
		</ul>
		<button type="button" onclick={onDismiss}>Dismiss</button>
	</div>
{/if}

<style>
	.failures {
		border: 1px solid #b26a00;
		background: #fff8e1;
		border-radius: 4px;
		padding: 0.5rem 1rem;
		margin: 0.5rem 0;
	}
	ul {
		margin: 0 0 0.5rem;
		padding-left: 1.25rem;
	}
	.name {
		font-weight: 600;
	}
</style>
