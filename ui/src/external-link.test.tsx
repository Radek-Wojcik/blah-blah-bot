import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BackendProvider } from "./backend-context";
import { normalizeExternalUrl, openExternalUrl } from "./external-link";
import { createMockBackend } from "./ipc/mock";
import { ExternalLink } from "./views/ExternalLink";
import { MarkdownView } from "./views/MarkdownView";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("external URL scheme allowlist", () => {
  it("allows and normalizes http and https URLs", () => {
    expect(normalizeExternalUrl("https://github.com/settings/tokens?type=beta")).toBe(
      "https://github.com/settings/tokens?type=beta",
    );
    expect(normalizeExternalUrl("  http://localhost:8080/a#b  ")).toBe("http://localhost:8080/a#b");
    expect(normalizeExternalUrl("HTTPS://discord.com/developers/applications")).toBe(
      "https://discord.com/developers/applications",
    );
    expect(normalizeExternalUrl("https://[::1]:8443/ok")).toBe("https://[::1]:8443/ok");
  });

  it("rejects file:, javascript:, data:, ms-settings:, quotes, backslashes, and malformed URLs", () => {
    for (const bad of [
      "",
      "   ",
      "file:///C:/Windows/System32/calc.exe",
      "javascript:alert(1)",
      "JAVASCRIPT:void(0)",
      "data:text/html,<script>alert(1)</script>",
      "mailto:user@example.com",
      "ms-settings:display",
      "ftp://example.com/file",
      "transcript.md",
      "\\\\server\\share\\file",
      "http://\\\\server\\share",
      "http://\\host\\share",
      "https://example.com/a\\b",
      'https://example.com/"quote"',
      'https://example.com/?a="b"',
      "https://[]",
      "https://[::1",
      "https://.example.com/path",
      "https://",
      "https:///missing-host",
      "https://example.com/has space",
      "https://example.com/has\nnewline",
      "https://example.com/c1\u0085control",
    ]) {
      expect(normalizeExternalUrl(bad), bad).toBeNull();
    }
  });

  it("invokes backend.openExternalUrl only for allowed URLs", async () => {
    const spy = vi.fn(async () => {});
    const ok = await openExternalUrl("https://github.com/settings/tokens", {
      openExternalUrl: spy,
    });
    expect(ok).toBe(true);
    expect(spy).toHaveBeenCalledTimes(1);
    expect(spy).toHaveBeenCalledWith("https://github.com/settings/tokens");

    const badFile = await openExternalUrl("file:///C:/secret.txt", { openExternalUrl: spy });
    const badJs = await openExternalUrl("javascript:alert(1)", { openExternalUrl: spy });
    expect(badFile).toBe(false);
    expect(badJs).toBe(false);
    expect(spy).toHaveBeenCalledTimes(1);
  });
});

describe("ExternalLink and MarkdownView", () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
  });

  it("opens ExternalLink via backend.openExternalUrl and blocks unsafe schemes", async () => {
    const backend = createMockBackend();
    const openSpy = vi.spyOn(backend, "openExternalUrl").mockResolvedValue(undefined);

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <ExternalLink href="https://github.com/settings/tokens">Open token page</ExternalLink>
          <ExternalLink href="javascript:alert(1)">Bad link</ExternalLink>
        </BackendProvider>,
      );
    });

    const anchors = host.querySelectorAll("a");
    expect(anchors).toHaveLength(1);
    expect(anchors[0].href).toBe("https://github.com/settings/tokens");
    expect(anchors[0].rel).toContain("noopener");
    expect(host.textContent).toContain("Bad link");

    await act(async () => {
      anchors[0].click();
    });
    expect(openSpy).toHaveBeenCalledWith("https://github.com/settings/tokens");

    // Middle-click (auxclick, button 1) should also be intercepted instead of WebView2 popup.
    const aux = new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 });
    await act(async () => {
      anchors[0].dispatchEvent(aux);
    });
    expect(aux.defaultPrevented).toBe(true);
    expect(openSpy).toHaveBeenCalledTimes(2);

    // Backend errors are warned rather than silently swallowed.
    const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
    openSpy.mockRejectedValueOnce(new Error("shell failed"));
    await act(async () => {
      anchors[0].click();
    });
    expect(warnSpy).toHaveBeenCalledTimes(1);
    warnSpy.mockRestore();
  });

  it("opens in-app transcript when clicking Full transcript in MarkdownView", async () => {
    const backend = createMockBackend();
    const openUrlSpy = vi.spyOn(backend, "openExternalUrl").mockResolvedValue(undefined);
    const openTranscript = vi.fn();

    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <MarkdownView
            source={
              "See [GitHub](https://github.com/org/repo).\n\n---\n[Full transcript](transcript.md)\n"
            }
            variant="github"
            label="Report preview"
            onOpenTranscript={openTranscript}
          />
        </BackendProvider>,
      );
    });

    const transcriptBtn = Array.from(host.querySelectorAll("button")).find(
      (b) => b.textContent === "Full transcript",
    );
    expect(transcriptBtn).toBeDefined();
    await act(async () => {
      transcriptBtn!.click();
    });
    expect(openTranscript).toHaveBeenCalledTimes(1);

    const ghLink = host.querySelector("a");
    expect(ghLink?.href).toBe("https://github.com/org/repo");
    await act(async () => {
      ghLink!.click();
    });
    expect(openUrlSpy).toHaveBeenCalledWith("https://github.com/org/repo");
  });
});
