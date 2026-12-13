import type { DiscordPreview, PublishTargetName } from "../ipc/types";
import { notConnectedLine } from "../publish";

/**
 * Single combined block listing enabled integrations that are not connected yet (N-15).
 */
export function NotConnectedBlock(props: { notConnected?: PublishTargetName[] }) {
  const line = notConnectedLine(props.notConnected);
  if (!line) return null;
  return (
    <p className="notice" role="status" aria-label="Not connected integrations">
      {line}
    </p>
  );
}

/**
 * Preview of the Discord message(s) a publish will post (N-15): shows destination, mode,
 * pending report-link note when applicable, and each message exactly as it will be sent.
 */
export function DiscordMessagePreview(props: { preview: DiscordPreview }) {
  const { preview } = props;
  const messages = preview.messages.length > 0 ? preview.messages : [preview.text];
  const modeLabel =
    preview.mode === "bot" ? (preview.thread ? "Discord bot · thread" : "Discord bot") : "Webhook";

  return (
    <div className="topics-diff" aria-label="Discord message preview">
      <div className="publish-head">
        <h4 className="sub-head tight">Discord message preview</h4>
        <span className="chip">{preview.destination}</span>
        <span className="chip">{modeLabel}</span>
      </div>
      {preview.reportLinkPending && (
        <p className="section-hint">Report link added after publishing.</p>
      )}
      {messages.map((msg, idx) => {
        const label =
          messages.length === 1
            ? "Discord message"
            : preview.thread
              ? idx === 0
                ? "Summary message"
                : `Thread reply ${idx}`
              : `Message ${idx + 1} of ${messages.length}`;
        return (
          <div key={idx} style={{ marginTop: idx === 0 ? 0 : 8 }}>
            {messages.length > 1 && <p className="section-hint">{label}</p>}
            <pre className="report-pre" aria-label={label} tabIndex={0}>
              {msg}
            </pre>
          </div>
        );
      })}
    </div>
  );
}
