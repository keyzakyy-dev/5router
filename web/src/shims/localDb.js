// @/lib/localDb shim — every caller in the client graph is a server-only service.
export default {};
export async function getSettings() { return {}; }
export async function updateSettings() {}
export async function getProviderConnections() { return []; }
export async function updateProviderConnection() {}
export async function cleanupProviderConnections() {}
export async function getApiKeys() { return []; }
