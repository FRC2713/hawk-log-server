# Bulk robot corrections in the Library

**Proposed first release** — Add **Change robot** for one or more recordings. Someone who imported Tempest files under Meimcounting should be able to correct just those files in one operation, even when a filter matches only part of a session.

## Correct a batch

1. In **Library**, filter **Robot** to **Meimcounting**. Narrow by event, source or filename to exclude legitimate Meimcounting logs. Choose **Select logs** to show matching files grouped by session.
2. Choose **Select all matching logs**. Show the selected count, with checkboxes to exclude individual files or groups. For example, if only a WPILog matches in a session that also contains a Hoot file, show **1 of 2 logs match**. Leave the Hoot file unchecked. Let the user expand the session to inspect the other file and explicitly include it.
3. Choose **Change robot** and pick **Tempest**. Show team and season beside each name. Offer **New robot** if needed. Default a new robot's team and season from the selection when shared. Highlight any team or season changes before confirming.
4. Review the counts by current robot, destination, session splits and any renamed sessions. Allow inspection of filenames. Confirm with **Move 12 logs** for a 12-file selection. Cancel returns to the selection. No changes occur before confirmation.
5. Refresh the Library, clear selection and offer **View moved logs** for exactly the moved files. Keep the previous filters available so the user can check what remains under Meimcounting.

Changing filters or refreshing clears selection. **Select all** always uses the entire current result, including offscreen rows. Session checkboxes select matching files only and show a mixed state for partial selections. Never add files that arrive after selection.

## Session rules

| Case | Result |
|---|---|
| All files in a session move | Keep the group, session name, overrides, notes, team knowledge and timing offsets together. |
| Only some files move | Show the files moving and staying. Create a separate session for the moved group. Keep notes, knowledge and overrides with the original session. Use recorded values for the new group. Explain this in review and recalculate alignment on both sides. |
| Tempest already has the session name | Keep both sessions separate. Preview an available name such as **Practice (2)** using the existing suffix convention. Reserve names across the whole batch. Never merge by name alone. |
| Some files already belong to Tempest | Show the unchanged count and exclude those files from the move count. Disable confirmation if nothing would move. |
| The catalog changed during review | Reject the entire operation. Refresh and require another review. Never silently expand the selection or apply a subset. |

## Implementation order

1. **Make file selection precise.** In `src/web/logs.js`, extract the predicate from `filterLibrary`. Today a single matching file admits the entire session. Return both matching files and full membership per session. Use a set of file hashes for selection. In `src/web/index.html`, use native checkboxes beside session links, the existing robot picker pattern and a review dialog.
2. **Plan and commit one move.** Expose the existing `server_state.revision` in the same snapshot as `/catalog`. Add authenticated `POST /move-logs` in `src/main.rs` and the browser allowlist in `src/auth.rs`. Accept preview or apply, the catalog revision, explicit file hashes and a destination robot. Use the existing metadata request limit. Reject empty, duplicate or unknown hashes and invalid destinations. Resolve the destination and compute a deterministic plan on the server. Preview is read-only. Apply checks the revision and repeats the same planning logic inside the writer transaction. Return HTTP 409 on stale review.
3. **Change assignments in place.** Keep `/metadata` for edits within one session. In `src/core/store/catalog.rs`, reuse robot validation and `Metadata::ids` because session IDs depend on the robot. Create destination sessions, update selected `alignments.session_id` values, then remove emptied sessions and their knowledge rows. Refresh derived events where season or overrides changed. Recompute timing only for split groups. Increment the revision once and commit. Any error rolls back the batch. Originals, source and field IDs, and decoded samples stay untouched.
4. **Refresh affected views.** Return counts and new session IDs. Update Library links and completed import rows from the refreshed catalog. Distinguish a failed refresh after commit from a failed move. The change applies to this server only. Existing upload fingerprints make changed files pending. If already published, correct the team copy separately. A conflicting push stays **Needs review**.

## Acceptance checks

- Use a small fixture with a paired WPILog and Hoot, a second session, an unrelated Meimcounting log and an existing Tempest session. Verify combined filters match the same file, selection counts, exclusions, cancel and keyboard operation.
- Move complete sessions and verify annotations, offsets, sample counts and file identities survive. Repeat with a source filter that selects only the WPILog. Check that the Hoot stays behind and neither side references the other's clock.
- Cover name collisions, changed season, stale review, denied access and an injected failure after the first reassignment. Verify no partial move. Check duplicate import, backup and restore, and cloud conflict behavior after a successful move.

## Prevent a repeat

Show the selected robot and file count beside **Import logs** before upload. Add **Review this import** using successful, newly imported receipts, excluding duplicates and failures. For later recovery across browser sessions, persist an import batch identifier and timestamp and add a batch filter. Existing files have no reliable batch identifier, so use the current filters for this incident.

Defer bulk deletion. The server currently detects duplicates by file content and rejects conflicting assignments. Re-upload alone cannot correct ownership. If a repair is needed before the move feature ships, use a verified backup and restore a corrected copy into a fresh library. Compare assignments, counts and annotations before considering a cutover. Keep the original library intact.
