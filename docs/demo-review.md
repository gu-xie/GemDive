# GemDive voice demo review

The 2 min 04 s recording was reviewed alongside the matching local dispatch and tool events. Times are approximate. A successful dispatch means macOS received input. It does not establish that the intended content opened.

| Recording | Observation | Change and remaining checks |
| --- | --- | --- |
| 0:07–0:23 | Chrome, X and DHH's profile opened. Early tool calls failed because the task had no approval yet. | Tool descriptions now state the approval prerequisite. Early calls can still fail safely. Check whether a live session needs a retry. |
| 0:23–0:40 | Scrolling worked, but a finish attempt overlapped a new command. Another scroll had to wait for a new plan. | Verification checks for new input and changes to the task before closing the gate. A premature finish reports task state. Scroll continuations can reuse the last local scroll in the same task revision. |
| 0:41–0:46 | The painting was visible. The first target reference failed, then the click opened the benchmark post below it. | Recognized image requests require a native-resolution inspection and a click inside that region using the returned observation ID. The model still has to identify the right image. |
| 0:47–0:53 | “Go back” led to a stale target, a blocked wallpaper click and direct navigation to the profile. | The spoken correction can use browser Back in an approved Do task. Verify restoration of the feed position in Chrome. |
| 0:54–1:01 | Two scrolls and a click were queued together, followed by a separate planner scroll. | Compiled batches reject pointer actions after scrolling. The Live and Decision paths claim a command exclusively. Image requests use the Live inspection path. |
| 1:02–1:08 | The browser's Gemini sidebar opened and shifted the page. The painting then opened with the sidebar still visible. | Recognized image clicks cannot invoke a named browser control, snap to a nearby control or run a batch. Retain the existing stale-frame, window and focus checks. |
| 1:09–1:17 | Selecting the boat triggered a click. Highlighting it took two preview calls, and the cursor label covered part of the subject. | Treat a subject selection following an image command as a preview by default. Keep the ring and show the label in the island. Check that the ring frames the boat on a live screen. |
| 1:18–1:31 | The game opened. Both New Game and its confirmation worked. The island still described the earlier profile scroll. | Show the current action and completed count with the approved plan available on hover. The approved scope itself stays unchanged. |
| 1:31–1:58 | Two spoken Ups corresponded to four dispatched Ups. Down also duplicated. Right and Up commands sometimes arrived together. A caption near 1:36 showed “好。” during the English commands. | Local direction lists preserve order and count. Suppress additional single and batched actions for locally handled turns. Live instructions no longer encourage autonomous moves during manual control. Speech recognition errors and delayed transcripts remain possible. |
| 1:58–2:04 | Stop ended the session and the island returned to standby. | Preserve this behavior. Verify that no pending action executes after Stop. |

## Live acceptance check

Use a disposable browser session with no sensitive content. Repeat the spoken sequence on a feed with a painting above a different post. Check that the image opens without the sidebar, Back restores the feed, and highlighting causes no click. Try a manual game with the following sequence.

`Up Up Down Left Right Right Right Left Up Up Down Stop`

Expect 11 arrow dispatches in that order and no extra moves. Compare dispatch events with spoken input because an arrow can leave the board unchanged. Repeat with pauses and with multiple directions spoken together. Check both the caption and the dispatched keys. The offline suites exercise command handling, targeting policy, UI and safety behavior. They do not reproduce the live speech model or verify its visual choices.
