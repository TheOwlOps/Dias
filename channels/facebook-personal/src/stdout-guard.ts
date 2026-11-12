// stdout is the MCP protocol channel: EVERYTHING informational
// must go to stderr. The chat library logs through console.*, so the
// redirect must run before anything imports the library seam.
// server.ts imports this module first for exactly that reason.
console.log = (...a: unknown[]) => console.error(...a);
console.info = (...a: unknown[]) => console.error(...a);
console.warn = (...a: unknown[]) => console.error(...a);
export {};
