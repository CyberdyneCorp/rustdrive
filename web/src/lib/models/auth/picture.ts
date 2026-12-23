/** Where Google keeps account pictures; the `img-src` of deploy/web/Caddyfile allows the same host. */
const PICTURE_ORIGIN = 'https://lh3.googleusercontent.com';

/** The `picture` claim when it is an address the page may load, else undefined: the initials stay. */
export function pictureUrl(claim: unknown): string | undefined {
	if (typeof claim !== 'string' || !URL.canParse(claim)) return undefined;
	const url = new URL(claim);
	const plain = url.username === '' && url.password === '';
	return plain && url.origin === PICTURE_ORIGIN ? url.href : undefined;
}
