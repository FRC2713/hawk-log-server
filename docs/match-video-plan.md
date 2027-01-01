# Scouting imports and match video

Hawk Log Server stores completed exports and can [pull match videos](../README.md#pull-match-videos). A separate analyzer on any machine, including the Mac mini, can create the same ZIP. The analyzer handles model runs and job management. See the [operator instructions](../README.md#import-scouting-data) and [agent guide](../src/mcp/scouting.md).

## Import and storage

Use the existing authenticated `POST /api/logs`. JSON with provider `frcscout` and match_key downloads [metadata](https://frcscout.app/data/2026new_qm33/meta.json) and [frame measurements](https://frcscout.app/data/2026new_qm33/frames.json) from a fixed host. The browser accepts keys and links. Only one pull runs at a time. The provider's CDN caches each file for five minutes, so compare their Last-Modified times and reject pairs stored more than 30 seconds apart. For offline imports send an `application/zip` archive with the same files paired by folder. An external scheduler can call the same endpoint when an export changes.

The [importer](../src/core/store/scouting.rs) validates the pair and commits one match at a time. A missing partner or mismatched ID fails that pair. Bad archive structure, size limits or database errors can stop an import. Retrying the same uncompressed bytes is safe. Each distinct pair has a SHA-256 over the length-prefixed metadata and the frame file. The [DuckDB schema](../src/core/store/scouting.sql) keeps both original JSON texts in `scouting_exports`. Access the full export through narrow JSON paths. Rebuild derived rows with `/api/reprocess` using that hash.

| Surface | Scope |
|---|---|
| `/api/catalog` scouting list, MCP catalog kind matches, `scout_matches` | Active export per match key, newest export time then greatest hash |
| `scout_teams` | One summary per tracker slot, including withheld rows |
| `scout_tracks` | One position per slot and analysis frame, with detection and identity indicators |
| `scout_events` | One row per launch detection, including simultaneous and unassigned launches |
| `scouting_exports`, `scouting_teams`, `scouting_tracks`, `scouting_events` | All revisions, keyed by sha256 |

The [team page](https://frcscout.app/js/teampage.js) can use separate [season figures](https://frcscout.app/data/season_matches.json) and [ratings](https://frcscout.app/data/season.json). They are outside the match import. Report actual coverage before making season comparisons.

## Clock and video

An uninterrupted export uses the measured auto-start frame and rational frame rate to estimate elapsed match microseconds. Missing start evidence, reported clock gaps or cuts can leave the whole match unaligned. Original frame indices remain available. Before comparing robot logs the agent must verify the attempt and align enable transitions independently.

[Frame retrieval](../src/frames.rs) reads one downloaded or operator-supplied MP4 per match key. Its JSON timing file maps continuous intervals to video time. `POST /api/frames` and MCP `get_match_frames` share one implementation. FFmpeg seeks forward to a picture within 50 ms of each requested time and returns the observed presentation timestamp. Images are unavailable outside declared coverage. MCP `get_match_contact_sheet` arranges frames from the same decoder in one image, and the MCP matches catalog lists the declared ranges. Back up video separately. Server backups include scouting data, while server-to-server log push covers robot logs only.

## Verification examples

[Newton Q33](https://frcscout.app/data?match=2026new_qm33) lists 2713 third on the blue roster but tracks it as B1. Its estimated fuel is 126 (101–163, grade B). The provider reports overlapping shooting with a partner. The frame file describes 6,341 analysis frames with tracks starting at frame 191. It contains no video pixels.

* [Boston Q13](https://frcscout.app/data/2026mabos_qm13/meta.json) lists 2713 in R3 and withholds its scouting summary. Keep the appearance, reason and null measures. A zero would distort the averages.
* [Boston Q22](https://frcscout.app/data/2026mabos_qm22/meta.json) puts 2713 in tracker slot R1, **second** in the official red lineup. Its estimate is 231 fuel (208–255), with 43 in auto and 171.4 m traveled. The official red score is 297. Preserve both identities and both kinds of measurement.
* The [Q22 frame data](https://frcscout.app/data/2026mabos_qm22/frames.json) has an R1 launch toward its own hub at frame 365. With auto starting at 188 and an analysis rate of 29/1, that is `round((365 - 188) × 1,000,000 / 29) = 6,103,448 µs` after start on this uninterrupted interval. The track at index 177 gives (12.777, 0.365) m. Two separate launch rows at frame 370 share a slot and target. Preserve both. A detected launch alone cannot establish a make.

These are observations of mutable exports. Pin the input bytes for any regression fixture. The [download index](https://frcscout.app/data/downloads/index.json) listed Greater Boston at about 39 MB for 90 matches. As a separate planning estimate, 90 four-minute recordings at 8 Mbit/s would need about 21.6 GB before backups. Let users select which matches get video.
