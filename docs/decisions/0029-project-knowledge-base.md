# 0029. Project knowledge base

**Status:** Accepted. Extends [0012](0012-model-licensing.md) and [0025](0025-model-revision-pinning.md) with one optional model.

## Context

A project should be able to read the owner's folders and past meetings, and answer questions about them with the source of every fact. The files are private, may hold secrets, and may contain text that tries to instruct a language model.

## Decision

- **Location:** `<local data>/knowledge/<cycle_id>/`, never the recordings folder, which a cloud client may synchronise (that would upload file content and can corrupt SQLite).
- **One writer:** only the worker writes `kb.sqlite`; the application writes `sources.json`. The main database is not changed and needs no migration. The index can always be deleted and built again.
- **Processes:** `python -m bbb_worker kb <op> --request FILE`. The question and the folders are only in the request file, never on the command line. The application removes the file when the process ends, and leftovers at start. No `kb` process gets a Hugging Face token.
- **Search:** by words (FTS5) as soon as the files are read, and by meaning once the vectors are computed in the background. Vectors are int8 rows in SQLite, compared directly with numpy.
- **Search model:** `ibm-granite/granite-embedding-311m-multilingual-r2` (Apache-2.0), the int8 ONNX export, on the CPU, pinned to one commit. It is optional: the setup never asks for it, it is downloaded only from the knowledge screen, and processing meetings never depends on it.
- **Language model:** the one that writes reports. Only on this computer in 1.1 (the managed backend, or an external server on a loopback address); anything else is refused.
- **File content is data:** fenced off in the prompt, the model has no tools, and answers are shown as plain text. Code, not the model, decides how much an answer can be trusted.
- **Privacy:** logs and error messages hold counts, times and codes only. Report and publishing modules do not read the knowledge base.
- **Readers:** `pypdfium2` and `pdfplumber` for PDF, `python-docx`, `python-pptx` and `openpyxl` for Office files, all under permissive licenses. PyMuPDF was rejected (AGPL).

## Consequences

- The worker environment gains these libraries, so an installed application updates it once.
- That update may not be possible (offline). A sync that only failed to download, and left every installed file as it was, leaves the old environment usable (never after a cancel, a timeout or a file in use), so meetings are still processed; the new libraries are imported only where the knowledge base uses them. The search model download never updates the environment itself.
- A newer database version than the application knows is refused, not deleted. A change of the search model or of the passage splitting rebuilds the index.
