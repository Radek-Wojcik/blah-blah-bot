import { useEffect, useState } from "react";
import { useBackend } from "../backend-context";

/** Says why exports refuse the configured save folder; nothing when they take it. */
export function SaveFolderNotice({ folder }: { folder: string }) {
  const backend = useBackend();
  const [problem, setProblem] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    void backend
      .checkSaveFolder(folder)
      .then((p) => !cancelled && setProblem(p))
      .catch(() => !cancelled && setProblem(null));
    return () => {
      cancelled = true;
    };
  }, [backend, folder]);
  return problem ? (
    <p className="error" role="alert">
      {problem}
    </p>
  ) : null;
}
