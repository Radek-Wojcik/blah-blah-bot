/** What the interface calls things that have another name on Linux. */

/** The mock backend and the demo describe a Windows computer, whatever the browser runs on. */
const isLinuxApp = "__TAURI_INTERNALS__" in window && navigator.userAgent.includes("Linux");

/** Where the system keeps passwords and tokens. */
export const SECRET_STORE = isLinuxApp ? "system keyring" : "Windows Credential Manager";
export const TRASH = isLinuxApp ? "trash" : "Recycle Bin";
export const LLAMA_SERVER_FILE = isLinuxApp ? "llama-server" : "llama-server.exe";
export const LLAMA_SERVER_EXAMPLE = isLinuxApp
  ? "/usr/local/bin/llama-server"
  : "C:\\Tools\\llama\\llama-server.exe";

/** The file name of a program. */
export function programFile(stem: string): string {
  return isLinuxApp ? stem : `${stem}.exe`;
}
