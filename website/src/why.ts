// The "Why jrs" page: static prose, so only the shared chrome is wired up.

import { $$, highlight, setupCopy } from "./shared";

for (const pre of $$<HTMLPreElement>("pre[data-lang]")) highlight(pre);
setupCopy();
