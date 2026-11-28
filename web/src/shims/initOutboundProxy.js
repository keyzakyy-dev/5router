// @/lib/network/initOutboundProxy shim — applies proxy env on the server process only.
export async function ensureOutboundProxyInitialized() { return false; }
export default ensureOutboundProxyInitialized;
