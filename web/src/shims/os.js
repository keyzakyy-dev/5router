// Browser stand-in for node:os. Reached from open-sse/providers/shared.js, which builds
// Claude-CLI spoof headers at module scope. The client graph only imports registry/model
// constants for rendering — it never sends those headers — so the host values here are
// placeholders matching a Linux x64 host.
export const platform = () => "linux";
export const arch = () => "x64";
export const release = () => "";
export const hostname = () => "";
export const type = () => "Linux";
export const cpus = () => [];
export const totalmem = () => 0;
export const freemem = () => 0;
export const homedir = () => "/";
export const tmpdir = () => "/tmp";
