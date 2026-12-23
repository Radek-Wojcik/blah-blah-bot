import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { BackendProvider } from "../backend-context";
import { createMockBackend } from "../ipc/mock";
import { Main } from "./Main";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;

async function flush(ticks = 8) {
  for (let i = 0; i < ticks; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
}

beforeEach(() => {
  window.history.replaceState(null, "", "/?page=project&cycle=NOMAD");
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  window.history.replaceState(null, "", "/");
});

async function click(text: string) {
  const button = Array.from(host.querySelectorAll("button")).find(
    (b) => b.textContent?.trim() === text,
  );
  expect(button, text).toBeDefined();
  await act(async () => button!.click());
  await flush();
}

const heading = () => host.querySelector(".content h2")?.textContent?.trim();

describe("Knowledge and Ask from a project", () => {
  it("opens both screens and returns to the project", async () => {
    const backend = createMockBackend({ clockRate: 0 });
    await act(async () => {
      root.render(
        <BackendProvider value={backend}>
          <Main />
        </BackendProvider>,
      );
    });
    await flush();
    const project = heading();

    await click("Knowledge");
    expect(heading()).toBe("Knowledge");
    expect(host.querySelector(".content .chip")?.textContent).toBe("NOMAD");

    await click("Back to project");
    expect(heading()).toBe(project);

    await click("Ask");
    expect(heading()).toBe("Ask");

    await click("Back to project");
    expect(heading()).toBe(project);
  });
});
