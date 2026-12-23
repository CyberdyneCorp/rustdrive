import type { DriveFile } from '$lib/models/drive/types';
import type { MenuItem } from '../ui/MenuList.svelte';
import { menuKeys } from './shortcuts';

type OnItem = (file: DriveFile) => void;

export interface ItemActions {
	onRename: (file: DriveFile, name: string) => Promise<boolean>;
	onStar: OnItem;
	onDownload: OnItem;
	onVersions: OnItem;
	onShare: OnItem;
	/** Move, copy and trash one item. Search results leave them out. */
	onMove?: OnItem;
	onCopy?: OnItem;
	onTrash?: OnItem;
	/** Opens the item's labels for attaching and detaching. */
	onLabels?: OnItem;
	/** Opens the file's storage panel: IPFS pins and Arweave archives (phase 6). */
	onStorage?: OnItem;
}

/** What can be done with the whole selection. */
export interface SelectionActions {
	onMove: () => void;
	onCopy: () => void;
	onTrash: () => void;
}

/** What the list itself does with an item, beside the actions of its owner. */
export interface ListActions {
	onOpen: OnItem;
	onStartRename: OnItem;
}

/** The menu entry of an action on `file`, or none when the action is not offered. */
function entry(file: DriveFile, run: OnItem | undefined, item: Omit<MenuItem, 'onSelect'>): MenuItem[] {
	return run ? [{ ...item, onSelect: () => run(file) }] : [];
}

/** The actions of an item that have no button on its row: its "More actions" menu (W5). */
export function moreActions(file: DriveFile, actions: ItemActions, list: ListActions): MenuItem[] {
	const keys = menuKeys();
	const ofFile = (run: OnItem | undefined) => (file.kind === 'file' ? run : undefined);
	return [
		...entry(file, list.onStartRename, { label: 'Rename', icon: 'edit', keys: keys.rename }),
		...entry(file, actions.onMove, { label: 'Move', icon: 'move' }),
		...entry(file, actions.onCopy, { label: 'Copy', icon: 'copy' }),
		...entry(file, actions.onLabels, { label: 'Labels', name: `Labels of ${file.name}`, icon: 'tag' }),
		...entry(file, ofFile(actions.onVersions), { label: 'Versions', icon: 'history' }),
		...entry(file, ofFile(actions.onStorage), { label: 'Storage', name: `Storage of ${file.name}`, icon: 'storage' }),
		...entry(file, actions.onTrash, { label: 'Trash', icon: 'trash', danger: true, keys: keys.trash })
	];
}

/** The right-click menu of an item: what its row's link and buttons do, then "More actions". */
export function itemMenu(file: DriveFile, actions: ItemActions, list: ListActions): MenuItem[] {
	const opens = file.kind === 'file' || file.kind === 'folder';
	return [
		...entry(file, opens ? list.onOpen : undefined, { label: 'Open', icon: file.kind === 'folder' ? 'folder' : 'file' }),
		...entry(file, actions.onStar, { label: file.starred ? 'Unstar' : 'Star', icon: 'star' }),
		...entry(file, actions.onShare, { label: 'Share', icon: 'share' }),
		...entry(file, file.kind === 'file' ? actions.onDownload : undefined, { label: 'Download', icon: 'download' }),
		...moreActions(file, actions, list)
	];
}

/** The right-click menu of a selected item when several are selected. */
export function selectionMenu({ onMove, onCopy, onTrash }: SelectionActions): MenuItem[] {
	return [
		{ label: 'Move', icon: 'move', onSelect: onMove },
		{ label: 'Copy', icon: 'copy', onSelect: onCopy },
		{ label: 'Trash', icon: 'trash', danger: true, keys: menuKeys().trash, onSelect: onTrash }
	];
}
