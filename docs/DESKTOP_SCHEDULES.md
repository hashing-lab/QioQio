# Desktop schedules and run review

- Open **Schedules** from the sidebar. Run history includes recorded local and current-daemon runs.
  New claims distinguish Run now from a timer. Older records remain Unknown.
- A local run can link to its observed conversation and checkpoint. Document links are offered
  only for successful writes observed in the matching local workspace.
- In the unified Diff, right-click a line and choose **Comment on this line**.
  **Add to draft** appends the note without sending it. Review and send the draft yourself,
  then refresh the Diff to review the new revision.
- Existing Cron schedules keep their saved fixed offset. To use an IANA zone, enter
  **CRON_TZ=Asia/Shanghai 0 9 * * MON-FRI**. Missing DST minutes are skipped and
  repeated wall-clock minutes use the first occurrence. Desktop and daemon must both support
  named zones. Runs more than five minutes overdue are skipped, not replayed in a batch.
- **Notices** is opt-in. New failures can produce an in-app notice while Desktop is open.
  The README option monitors one bounded file per chosen local project. It reports content
  changes without launching tasks or sending data anywhere.
- Independent background-job sources and live PR webhooks are not registered by these screens.
