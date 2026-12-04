import type { LinkRole } from '$lib/models/sharing/LinksApi';
import type { ShareRole, Subject, SubjectType } from '$lib/models/sharing/SharingApi';

export const ROLE_LABELS: Record<ShareRole, string> = {
	viewer: 'Viewer',
	commenter: 'Commenter',
	editor: 'Editor',
	owner: 'Owner'
};

export const LINK_ROLE_LABELS: Record<LinkRole, string> = {
	view: 'Can view',
	comment: 'Can comment',
	edit: 'Can edit'
};

export const SUBJECT_TYPE_LABELS: Record<SubjectType, string> = {
	user: 'User',
	group: 'Group',
	org: 'Organization'
};

/** "User ada", "Group 1f…", "Organization acme". */
export function subjectLabel(subject: Subject): string {
	return `${SUBJECT_TYPE_LABELS[subject.type]} ${subject.id}`;
}

/** The value of an optional number input: an empty field is `null`, not `undefined` or NaN. */
export function optionalNumber(value: number | null | undefined): number | null {
	return value === undefined || value === null || Number.isNaN(value) ? null : value;
}
