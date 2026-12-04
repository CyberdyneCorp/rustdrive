/** Addresses shared by playwright.config.ts, the fake servers and the specs. */
export const APP_PORT = 47173;
export const ISSUER_PORT = 47180;
export const API_PORT = 47190;
export const APP_ORIGIN = `http://127.0.0.1:${APP_PORT}`;
export const ISSUER = `http://127.0.0.1:${ISSUER_PORT}`;
/** The fake API (tests/e2e/fake-api.ts). */
export const API_URL = `http://127.0.0.1:${API_PORT}`;
export const CLIENT_ID = 'cyb_e2e_web';

/**
 * What serves the built app: `caddy` (default) runs deploy/web/Caddyfile in Docker, so the specs
 * see the real CSP; `preview` runs `vite preview`, which needs no Docker but sends no CSP, so the
 * CSP specs skip.
 */
export const APP_SERVER: 'caddy' | 'preview' = process.env.E2E_APP_SERVER === 'preview' ? 'preview' : 'caddy';

/** A user name that is also an XSS payload: it must show up as text. */
export const HOSTILE_NAME = '<img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script>quarterly.pdf';
