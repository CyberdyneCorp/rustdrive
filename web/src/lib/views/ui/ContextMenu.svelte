<script lang="ts">
	import type { OpenMenu } from './contextMenu';
	import MenuList from './MenuList.svelte';

	/** A right-click menu: a MenuList at a point (or at the focused element, from the keyboard). */
	interface Props {
		menu: OpenMenu;
		onClose: () => void;
	}

	let { menu, onClose }: Props = $props();

	function close(restoreFocus: boolean) {
		const { returnFocus } = menu;
		onClose();
		if (restoreFocus) returnFocus?.focus({ preventScroll: true });
	}
</script>

{#key menu}
	<MenuList label={menu.label} items={menu.items} anchor={menu.anchor} onClose={close} />
{/key}
