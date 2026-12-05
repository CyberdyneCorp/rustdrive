import type { ShareRole, SubjectType } from './SharingApi';

/**
 * The roles each kind of subject may hold, as the server enforces them (422
 * `invalid_role_for_subject` otherwise): users any role, groups viewer or editor, the
 * organization viewer only.
 */
export const ROLES_FOR_SUBJECT: Record<SubjectType, readonly ShareRole[]> = {
	user: ['viewer', 'commenter', 'editor', 'owner'],
	group: ['viewer', 'editor'],
	org: ['viewer']
};

export function roleAllowed(type: SubjectType, role: ShareRole): boolean {
	return ROLES_FOR_SUBJECT[type].includes(role);
}
