# 5. Link robot logs to scouting matches

**Status: built on feat/match-analysis.** Results are in results.md. Changes from the plan:

- The scouting tables are plan 1's `scouting_clock` and `scouting_timing`.
- Only values seen counting down by one are used. This drops the first value of each period and after a restart without special cases.
- The `enable_edges` fallback uses the auto start alone, with an expected error of 1.5 s. The measured lag between the two was up to 1.25 s, so the 0.3 s below was too hopeful.
- Without a wall clock, a link needs matching movement. Otherwise it is marked to check.
- `ReplayNumber` is not stored. The clock already separates replays.

**Verdict: reliable enough to automate.** Three checks, each with one job:
1. **Wall clock** chooses the match.
2. **Match timer** sets the time offset. The countdown on the broadcast and `/DriverStation/MatchTime` in the log are the same real value.
3. **Robot speed** independently confirms both.

All 25 log/match pairs passed all three. The timer and speed lags never differed by more than 0.20 s.

**Changed from the first version:** the timer replaces speed as the main sync, and mismatches are flagged in the library.

**Sign convention, used everywhere:** lag = (log time since the log's auto enable) − (`match_time_us`). Positive means the same moment has a later reading in the log than in the video.

## 1. Evidence

Two robots, two events. Log values came from the live server, snapshot 124, one query at a time, with no memory errors.

**Where the video timers came from.** I read `$.overlay.timer_s` on the server once, for f1m2. The next query was rejected by the SQL function allowlist before it ran. Following the "stop if any query fails" rule, I read no more `frames_json` there and downloaded the same public exports from frcscout.app instead. All 24 have the server's `exported_at`, and the first eight f1m2 entries match.

### How the timer lag is measured
- Pair equal values, auto and teleop apart. Skip 20 and 140, the first value after a restart, and 0.
- The log refreshes its value about every 0.6 s, so each tick is recorded 0 to 0.6 s late. One-second ticks against a 0.6 s refresh give only three delays, 0.2 s apart. So "median minus 0.3" works, but bounds are tighter: the true lag is at most the smallest difference, and at least the largest difference minus 0.6.
- Find the straight line that fits between those bounds for the whole match. This leaves about ±0.1 s, less when the timer drifts against the refresh.
- Trim the three latest ticks. Loop overruns make a few late.

### Results
Lags are in seconds at about 10 / 59 / 129 s of match time. Corr and Next come from the coarse speed sweep; Next is the best score more than 3 s from the peak. "Largest gap" is timer minus speed.

| Log | Match | Wall − TBA (s) | Corr | Next | Timer ticks | Timer lag | Speed lag | Largest gap |
|---|---|---|---|---|---|---|---|---|
| E3 | sf3m1 | −0.27 | 0.821 | 0.238 | 158 | 0.09 / −0.03 / −0.18 | −0.08 / −0.14 / −0.32 | +0.17 |
| E8 | sf8m1 | −0.34 | 0.876 | 0.208 | 158 | 0.70 / 0.65 / 0.45 | 0.56 / 0.48 / 0.42 | +0.17 |
| E11 | sf11m1 | −0.41 | 0.799 | 0.164 | 158 | 0.54 / 0.47 / 0.38 | 0.52 / 0.42 / 0.32 | +0.06 |
| E13 | sf13m1 | −0.53 | 0.786 | 0.144 | 158 | 0.23 / 0.10 / −0.06 | 0.16 / 0.06 / −0.14 | +0.08 |
| E14 (2) | f1m1 | −0.58 | 0.898 | 0.413 | 120 | 0.62 / 0.45 / 0.29 | 0.48 / 0.28 / 0.26 | +0.17 |
| E15 (3) | f1m2 | −0.06 | 0.819 | 0.316 | 158 | 0.84 / 0.74 / 0.57 | 0.72 / 0.68 / 0.46 | +0.12 |
| Q5 | qm5 | 0.79 | 0.877 | 0.192 | 123 | 0.21 / 0.10 / 0.04 | 0.08 / −0.02 / −0.06 | +0.13 |
| Q12 | qm12 | 0.69 | 0.888 | 0.245 | 158 | 0.26 / 0.16 / 0.06 | 0.18 / 0.02 / −0.02 | +0.14 |
| Q17 | qm17 | 0.22 | 0.824 | 0.191 | 158 | 0.89 / 0.84 / 0.65 | 0.80 / 0.68 / 0.54 | +0.16 |
| Q21 | qm21 | 0.26 | 0.761 | 0.199 | 158 | 0.87 / 0.76 / 0.60 | 0.68 / 0.56 / 0.40 | +0.20 |
| Q27 | qm27 | 0.61 | 0.850 | 0.171 | 158 | 0.67 / 0.56 / 0.42 | 0.60 / 0.44 / 0.28 | +0.14 |
| Q33 | qm33 | 0.24 | 0.725 | 0.164 | 158 | −0.12 / −0.07 / −0.32 | −0.14 / −0.22 / −0.34 | +0.15 |
| Q48 * | qm48 | 0.46 | 0.738 | 0.183 | 158 | 0.54 / 0.43 / 0.28 | 0.44 / 0.32 / 0.26 | +0.11 |
| Q58 | qm58 | 1.13 | 0.857 | 0.177 | 158 | 0.31 / 0.20 / 0.11 | 0.22 / 0.10 / −0.04 | +0.15 |
| Q64 | qm64 | 0.91 | 0.880 | 0.197 | 132 | 0.64 / 0.60 / 0.50 | 0.60 / 0.50 / 0.36 | +0.14 |
| 148 Q15 | txcmp2 qm15 | 24.28 | 0.864 | 0.093 | 158 | 0.85 / 0.88 / 0.88 | 0.88 / 0.76 / 0.86 | +0.12 |
| 148 Q29 | qm29 | 24.65 | 0.809 | 0.228 | 158 | 1.25 / 1.25 / 1.26 | – / 1.06 / 1.08 | +0.19 |
| 148 Q42 * | qm42 | 24.13 | 0.719 | 0.550 | 84 | 0.67 / 0.64 / – | 0.52 / 0.66 / – | +0.15 |
| 148 Q42 after restart * | qm42 | via first log | 0.766 | 0.556 | 56 | – / – / 0.66 | – / – / 0.78 | −0.12 |
| 148 Q47 | qm47 | 23.87 | 0.841 | 0.275 | 158 | 0.46 / 0.47 / 0.46 | 0.36 / 0.46 / 0.48 | +0.10 |
| 148 Q58 | qm58 | 23.96 | 0.831 | 0.243 | 158 | 0.78 / 0.79 / 0.79 | 0.66 / 0.70 / 0.74 | +0.12 |
| 148 Q67 | qm67 | 24.08 | 0.823 | 0.309 | 158 | 0.89 / 0.91 / 0.90 | 0.84 / 0.84 / 0.90 | +0.07 |
| 148 Q72 | qm72 | 23.66 | 0.878 | 0.188 | 158 | 0.46 / 0.48 / 0.48 | 0.38 / 0.40 / 0.44 | +0.08 |
| 148 Q77 * | qm77 | 23.79 | 0.730 | 0.274 | 158 | −0.02 / −0.03 / −0.05 | −0.12 / −0.02 / 0.00 | +0.10 |
| 148 Q87 | qm87 | 23.00 | 0.725 | 0.160 | 158 | 0.62 / 0.64 / 0.61 | 0.46 / 0.52 / 0.44 | +0.17 |

\* Fitted by pairing each tick directly, which the plan uses. The others fit log and video ticks separately and subtract, which is slightly looser when the timer runs unevenly.

### Wrong pairs

| Case | Best corr | Timer fit | Meaning |
|---|---|---|---|
| E14 (first) vs f1m1 | 0.228 | **0.23 / 0.07 / −0.08, looks perfect** | Not this play. Wall clock is 2,499 s off |
| E11 vs f1m1 | 0.405 | not run | Highest of 273 wrong 2713 pairs |
| P4, Q52 (no export) | 0.361, 0.371 | not run | Correctly fit nothing |
| 148 Q72 vs qm67 | 0.586 | not run | Highest of 80 wrong 148 pairs |

### What this shows
- **The timer cannot tell matches apart.** Every match has the same countdown, so a wrong match fits just as well. The clock and speed must do that job.
- **The timer is very clean.** All 24 exports have every value from 19 to 1 and 139 to 1, in order, with no misreads.
- **No whole-second rounding difference.** Timer minus speed is −0.12 to +0.20 s over 71 comparisons. A rounding difference would show as about 1 s.
- **The timer reads about 0.1 s later than speed on average.** The cause is unknown (display delay or smoothing in either signal), so I would not correct for it. Quote accuracy as ±0.2 s.
- **It fixes what speed could not.** Q29's auto lag was unusable from speed (few samples); the timer gives 1.25 s. Q42 after its restart needs no wall clock to get its offset.
- **f1m1 was played twice.** `ReplayNumber` is 1 in E14 and 2 in E14 (2). The export covers the replay.

### Is the drift a rounded frame rate?
No, not rounding. Two things are mixed in the 29.13 frames per timer second:
- **The match timer itself runs slow in some matches**, in the log as well as the video: about 0.2% in f1m2 and 1.0% in txcmp2 qm77. This cancels out when ticks are paired.
- **MAREA video time runs about 0.2% fast against the log** (0.1 to 0.4%), whether the export says 27.5, 29 or 30 fps. Rounding would vary between those rates. TXCMP2 matches with a complete log show no such error.

The second part explains the drift: 0.2% over 119 s is 0.24 s, and speed showed 0.23 s on average. The cause inside the export is unknown. The fix is to store a rate with the offset.

**Not tested:** exports with cuts or null `match_time_us` (none of the 25 in the library has either), withheld teams, a missing or misread timer, and a third robot.

## 2. Recommended design

### Choose the match
Candidates are active exports that list the log's team and where |log clock at match start − `tba.time`| ≤ 120 s. True pairs were within 25 s; the robot's closest exports are 1,720 s apart. A log that starts mid-match uses overlap with the match window.

Without a valid clock on both sides, fall back to `missing.rs::match_id`. Its rule (1-13 are sfNm1, 14 on are finals) holds here and matches [The Blue Alliance's table](https://github.com/the-blue-alliance/the-blue-alliance/blob/py3/src/backend/common/consts/playoff_type.py) for eight alliances. Limits: that table runs to 19 and our code stops at 16; four-alliance finals start at 6; it cannot separate replays.

### Set the offset

| Order | Method | Use when | Expected error |
|---|---|---|---|
| 1 | `timer` | At least 30 shared ticks, no more than 10% rejected, bounds cross by no more than 0.1 s | ±0.2 s |
| 2 | `speed` | No usable timer, corr ≥ 0.65 on at least 30 s of samples | ±0.2 s |
| 3 | `enable_edges` | Neither of the above. Teleop start and match end against `events_t` | ±0.3 s |

**If the overlay is missing or misread:**
- **Some values missing:** use the rest if 30 remain.
- **Misread values:** drop any more than 0.7 s from the median lag of its period, and count them.
- **Too many dropped, or no timer:** use speed, then enable edges. Those edges may come from the same overlay, so they are not independent evidence.
- **No `MatchTime` in the log:** same fallback.
- **Cuts:** the export has no `match_time_us`, so there is nothing to offset against. Save the match key with no clock. The timer could rebuild time across cuts later; leave that out for now.
- **Different refresh interval:** measure it from the tick spacing. If ticks already lie within 0.1 s of a line, treat it as 0. Do not hard-code 0.6.

### Confirm with speed
- **corr ≥ 0.65 and within 0.5 s of the timer:** status `linked`.
- **More than 0.5 s apart, or corr < 0.65 on at least 30 s:** status `check`. Keep the timer offset and flag it.
- **No usable speed signal:** `linked` if the clock chose the match, with the method shown. If only the match number chose it, `check`.
- **No candidate, several candidates, or no offset:** `not_linked` with a reason.

**Main alternative: speed as the main sync.** Rejected. It needs a team-specific signal, breaks down with wheel slip or short data, and is no more accurate.

**Why not reuse `alignments` or `correlation.rs`?** `alignments` holds log-to-log offsets, has no rate, and is NULL for single-log sessions, which includes every TXCMP2 log. `correlation.rs` needs identical timestamps. `clocks.rs::load_evidence` is reusable for the wall clock.

## 3. Library warnings

**Where:** a `<details class="card pad">` in `#library`, above `#selection` in `src/web/index.html`, like "Cloud uploads". Hidden when empty, open when not. It ignores the library filters. Each row has a session link, the match and one message.

**Heading:** "Matches to check", followed by the count.

| Condition | Threshold | Text |
|---|---|---|
| Timer and speed disagree | > 0.5 s (largest seen 0.20) | "Log and video times may be off by 1.2 s. Compare a visible moment before using them together." |
| Speed does not fit | corr < 0.65 on ≥ 30 s (lowest true 0.719) | "Robot movement in this log doesn't match the video. Check the event and match number." |
| Clock and match number disagree | > 120 s, and no later play is linked | "This log was recorded 42 minutes before Final 1. Check the match number." |
| Robot not in the match | Team missing from the numbered export | "Team 2713 isn't listed in Qualification 12. Check the robot and match number." |
| Several matches fit | 2 or more candidates | "More than one match fits this log. Set the match number in Edit session." |
| Video cuts | Export has cuts and a log is linked | "This match video has cuts, so log times can't be matched to it. Pull the match again to check for a newer version." |
| No usable offset | All three methods failed | "Couldn't match log times to this video. Compare them by hand." |

**Do not warn for:**
- Practice logs, or logs where the robot was never enabled.
- A match with no scouting data. "Import missing matches" already lists those.
- An earlier play when the replay is linked. Session details say "First play of Final 1. Scouting data covers the replay."
- A fallback to speed or edges, a log cut short, a restart, or normal drift. Show the method and expected error in session details.

I expect no warnings on today's library, including E14. That follows from the measured values; nothing was run.

**Session details:** add a line per log in `showDetail`, such as "Final 2 · Matched by match timer · within 0.2 s".

## 4. Changes by file

- **`store/scouting.sql`, `scouting.rs`:** new table `scouting_timer(sha256, analysis_frame, seconds)`, about 160 rows per export, filled in `project()` while the JSON is already in memory. **Nothing should read `frames_json` for this later.** Fill existing exports one at a time on open.
- **`store/schema.sql`:** new derived table, one row per WPILog.
```sql
CREATE TABLE IF NOT EXISTS match_links (
    source_id VARCHAR PRIMARY KEY, match_key VARCHAR, scout_sha256 VARCHAR,
    status VARCHAR NOT NULL, problem VARCHAR,       -- linked | check | not_linked, and a code
    method VARCHAR,                                 -- timer | speed | enable_edges
    match_start_us BIGINT, match_rate DOUBLE,
    timer_ticks BIGINT, timer_rejected BIGINT,
    speed_correlation DOUBLE, speed_difference_us BIGINT,
    wall_delta_us BIGINT, error_us BIGINT
);
```
  `match_time_us = (source_time_us - match_start_us) * match_rate`. If the fitted line is lag = c + s × match time, then `match_start_us` = auto enable + c and `match_rate` = 1 / (1 + s).
- **`sources` view:** add `match_key`, `match_status`, `match_problem`, `match_start_us`, `match_rate`, `match_error_us`. Hoot logs inherit from the WPILog in their session, shifted by the two `offset_us` values.
- **`store/match_link.rs`** (new): `recompute(source_id)` and `recompute_match(match_key)`. Separate pure functions for the timer bounds and the speed sweep. Speed signal: a scalar named `MeasuredLinearSpeed`, else the mean absolute `Module<N>/DriveVelocityRadPerSec`.
- **When it runs:** `finish_decode` after `alignment::recompute`; `import_scout` for that export's teams; session edits and moves; `Store::open` for logs with no row. A failed fit is recorded and never fails the import. Deleting a log deletes its row.
- **`batches.rs`, `source_files`:** keep `ReplayNumber`. **`missing.rs::match_id`:** finals to 19.
- **`projection.rs::build_query`:** add `clock: "match"`, writing the literal start and rate into the SQL. Do not add `match_time_us` to `records`: filtering on it could not narrow the scan.
- **`catalog.rs::catalog`, `Recording`:** return the link fields. **`src/web/index.html`, `logs.js`:** the panel. The server sends problem codes and numbers; the page builds the text. `table()` only writes text, so use `row()` with a link.
- **`mcp.rs`, `frames.rs`, `frames/sheet.rs`, `scouting.md`, `SKILL.md` (all in flux):** return the link fields from `discover`, `sources` and `matches`. Frame tools accept `source_id` with `log_times_us` and return both times. Guides say to report `match_problem` and `match_error_us`.

## 5. Tests

**Timer (synthetic ticks)**
- Lag +0.5 s, rate 1.002, 0.6 s refresh: recovered within 0.1 s at start and end. A negative lag keeps its sign.
- A match timer running 1% slow in both sources changes neither lag nor rate.
- Auto 15 never pairs with teleop 15. A restart at 67 fits on the remaining ticks.
- Five misread values are dropped and counted. With 29 usable ticks, or no timer, the method becomes `speed`.
- A timer 1 s away from speed gives `check`, not a silent correction.

**Choice and status**
- Two logs with one match number, 2,500 s apart: only the one near `tba.time` links, though both timers fit.
- A match in the clock window with corr below 0.65 gives `check`.
- Cuts save the key with no clock. Never enabled gives `not_linked` with no problem code.
- Log first and export first give identical rows. A newer export replaces the row.
- A Hoot log inherits the shifted start. `match_id` maps E17 to f1m4.

**Page**
- Each problem code gives the exact text above. A replayed first play and a practice log give no row. The panel is hidden at zero.

## 6. Size, risks, dependencies

**Size: large.** Three parts: (a) timer table, clock choice, timer fit and link table; (b) speed check and warnings panel; (c) `build_query` and frame tools.

- Thresholds come from two robots and two events. Keep them as named constants.
- `tba.time` differs from the log clock by about 0 s at MAREA and 24 s at TXCMP2, unexplained. The 120 s window allows for it.
- The timer needs one export format and one broadcast overlay reader. Another provider would use the fallback.
- Plans 2 and 8 also touch catalogs; plan 8 gains most from `match_key` on `sources`.

## 7. Questions for the user
1. Should a warning have a "Hide" button that is remembered? I suggest waiting until one proves noisy.
2. Do you attend four-alliance events? If so we should store bracket size.

**Verified:** table values, replay numbers, the numbering table, code paths. **From the user's reply, as I read it:** E15 (3)'s early auto stop was an A-Stop. The timer kept running through it. **Inferred:** the cause of the MAREA rate error, and that today's library shows no warnings. **Not checked:** nothing was built or run.
