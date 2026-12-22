import { afterEach } from "vitest";

// React only logs duplicate sibling keys, yet they can leave stale nodes on screen
// (a dialog backdrop that never goes away), so any such message fails the test.
const duplicateKeys: string[] = [];
const logError = console.error;

console.error = (...args: unknown[]) => {
  const message = args.map(String).join(" ");
  if (message.includes("same key")) duplicateKeys.push(message);
  logError(...args);
};

afterEach(() => {
  const found = duplicateKeys.splice(0);
  if (found.length > 0) throw new Error(`Duplicate React keys:\n${found.join("\n")}`);
});
