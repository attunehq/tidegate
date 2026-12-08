// The user guide, for the people and agents who use Tidegate, is in docs/user-guide, beside the
// behavior it describes; Attune's site renders it at GUIDE. The app, the OpenAPI document, and the MCP server's instructions point to it. guide.test.ts checks the pages, and
// every page this repository names.

/** The guide's first page, which lists the others. */
export const GUIDE = "https://attune.inc/tidegate/docs";

/**
 * Where people get help with Tidegate: its community on GitHub, where anyone can ask a question or
 * report a bug and the answers stay searchable. This is the server's own `/community`, which
 * redirects to wherever the community lives (`COMMUNITY` in `crates/domain/src/paths.rs`), so
 * links keep working if it moves.
 */
export const SUPPORT_URL = "https://tidegate.attune.inc/community";

/**
 * Attune's email, for customers on a paid plan and for anything that shouldn't be public. It is
 * shown beside the community link and given to agents, which read text. The MCP server's
 * instructions spell out both (`crates/server/src/mcp/mod.rs`), and the contract suite holds them
 * to this.
 */
export const SUPPORT_EMAIL = "support@tidegate.attune.inc";

/**
 * A page of the guide, by its name, such as `agents`, or its markdown, such as `agents.md`. Its
 * first page, once `introduction`, is the guide's own address, whose markdown is `_index.md`, as
 * the server's `moved_guide_page` (`crates/domain/src/paths.rs`) also has it.
 */
export function guidePage(page: string): string {
  if (page === "introduction") return GUIDE;
  if (page === "introduction.md") return `${GUIDE}/_index.md`;
  return `${GUIDE}/${page}`;
}
