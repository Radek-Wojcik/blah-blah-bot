import type { KnowledgeErrorCode, KnowledgeSkipReason } from "../../ipc/types";

/** Why a file was left out, in the words of the owner. */
export const SKIP_REASONS: Record<KnowledgeSkipReason, string> = {
  cloud_placeholder: "only in the cloud, not downloaded",
  corrupt: "damaged file",
  encrypted: "password protected",
  excluded: "excluded by you",
  ignored: "skipped automatically",
  link: "link or junction",
  memory: "needs too much memory",
  secret: "may hold secrets",
  timeout: "took too long to read",
  too_large: "too large",
  unreadable: "cannot be read",
  unsupported: "unsupported type",
};

export const ERROR_MESSAGES: Record<KnowledgeErrorCode, string> = {
  bad_request: "The request was not accepted.",
  environment_not_ready: "The processing environment has to be updated first.",
  gpu_busy: "The graphics card is busy. Try again when recording and processing have finished.",
  index_busy: "The knowledge base is busy. Try again in a moment.",
  internal: "Something went wrong inside the app.",
  llm_not_local: "The knowledge base needs a language model that runs on this computer.",
  model_missing:
    "A model is not downloaded. Check the search model here and the report model in Settings.",
  newer_database:
    "This knowledge base was made by a newer version of the app. Update the app, or delete the knowledge base and scan again.",
  no_knowledge_base: "This project has no knowledge base yet.",
  timeout: "It took too long and was stopped.",
};
