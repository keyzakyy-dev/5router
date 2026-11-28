// @/shared/services/initializeApp shim — server-side singleton (watchdog, tunnel, DNS).
// bootstrap.js already guards on `typeof window === "undefined"`, so this is never called.
export default async function initializeApp() { return null; }
