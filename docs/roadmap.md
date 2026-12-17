# Roadmap

What comes next, in order. Update this page when work finishes or the order changes;
record the reasons in [decisions](decisions.md).

## Done

- **Offline catalog:** WPILog and Hoot import, concurrent publication, practice search,
  regeneration, backup and restore, maintenance.
- **Interpreted comparisons:** field mappings, clock alignment, alignment corrections
  with an HTML preview, consistent snapshots during changes.
- **Agent queries and reports:** both agent skills, self-contained HTML reports, sourced
  knowledge, query history.
- **Readable SQL:** persistent names, `observations`, `epochs` and `signals` views,
  direct DuckDB access, external-reader protection, view repair.
- **Epoch views (story 3.17):** one row per timestamp, one clock per source file,
  measured alignment. On ten real matches the app, CLI and a separate DuckDB process
  agree with an independently written decoder and oracle (see
  [real log facts](real-log-facts.md)).

## Next: shared analysis

1. **Shared cloud data and agent access.** The architecture is in
   [decisions](decisions.md) under Sharing and agent access. Target: about 10 GB
   uploaded across several seasons. Steps, in order:
   1. **Operations and shared identity in core.** Built in `src/core/sync.rs`: every
      edit records a replayable operation, the shared library exports change sets, and
      copies rewind and pull them. Tested between libraries on one machine; nothing
      goes over a network yet.
   2. **Server and HTTP API.** Built: `hawk-scope serve` with bearer tokens, the read
      and query endpoints, original uploads, operation replay and change-set downloads,
      plus `sync join|push|pull|now|status` on copies.
   3. **Agent access with nothing installed.** Built: `--remote` mode for the skill's
      helpers, the Claude plugin manifest and marketplace, `/mcp` with OAuth sign-in
      through the proxy, the `/tokens` page, field search that knows FRC synonyms
      (`names find`, `find_fields`), tested SQL recipes, and `evals/`: six questions
      with gold answers and tool-call budgets on a synthetic library, run through
      headless Claude in all three modes. Still to do: harder eval questions on a
      real team library, and a test with a real claude.ai connector behind Caddy.
   4. **Sync sign-in.** Built: a copy remembers its server at `sync join`, and
      `sign-in`/`sign-out` keep the token in the OS keychain. An existing library
      links from Library details or `sync join`. It merges files and edits with the
      shared library, or deletes its own data first. Still to do: measure a
      pull of a real season's logs.
   5. **Desktop sync status.** Built: a Sync button for copies with waiting and
      to-review counts, progress with actual counts, sign-in, and conflicts and refused
      edits listed with Dismiss (also `sync problems` and `sync dismiss`).
   6. **Deploy.** Running in the Proxmox container: each push to main publishes
      the server as a GitHub release that the container installs with
      `hawk-scope-update`, and `deploy/` holds the install, update and link
      scripts, systemd units and a nightly R2 backup. Built: the suite's
      `hawk-scope-link` container, with `hawk-scope-link` here, for the WireGuard
      link and the `scope.` site. Still to do: run the link, R2, and the real
      claude.ai connector test.

   Still open: who may create robots; whether replicas pull Parquet when re-importing
   is too slow (measure 10 GB first); and how Slack users map to roles.
2. **Browser sharing.** A teammate opens a link to an analysis, reads its context,
   interacts with it, and copies or extends it. Settle: access, hosting, provenance,
   retention and rerun guarantees. Candidate: marimo opened in the system browser.

## Deferred

No slot planned:

- Native charts and a saved SQL or chart workspace.
- REV log support.
- Clock drift correction (offsets are constant today).
- Linux and Apple Silicon macOS checks, done when preparing a release that claims them.

## Watch

- Query planning cost grows with each robot's published signals; revisit near 1,200
  signals per robot.
- File hashes for the Q58, E3, E8 and E11 evidence logs were not recorded.
