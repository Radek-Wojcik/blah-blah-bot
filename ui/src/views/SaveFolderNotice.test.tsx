import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { SaveFolderNotice } from "./SaveFolderNotice";

describe("SaveFolderNotice", () => {
  it("shows why a configured folder is refused, and nothing for a usable one", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    const container = document.createElement("div");
    const root = createRoot(container);
    const show = async (folder: string) => {
      await act(async () => {
        root.render(
          <BackendProvider value={backend}>
            <SaveFolderNotice folder={folder} />
          </BackendProvider>,
        );
      });
    };
    await show("\\\\server\\share");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("network location");
    await show("D:\\Notes");
    expect(container.querySelector('[role="alert"]')).toBeNull();
    await act(async () => root.unmount());
  });
});
