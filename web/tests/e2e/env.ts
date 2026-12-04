/** Addresses shared by playwright.config.ts, the fake issuer and the specs. */
export const APP_PORT = 47173;
export const ISSUER_PORT = 47180;
export const APP_ORIGIN = `http://127.0.0.1:${APP_PORT}`;
export const ISSUER = `http://127.0.0.1:${ISSUER_PORT}`;
/** Nothing listens here; the shell does not call the API yet. */
export const API_URL = 'http://127.0.0.1:47190';
export const CLIENT_ID = 'cyb_e2e_web';

/** A user name that is also an XSS payload: it must show up as text. */
export const HOSTILE_NAME = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script>quarterly.pdf';
