# Chat processing history

[English](README.md) | [繁體中文（台灣）](README-zh-tw.md)

The chat initially shows the latest status. Use the arrow on the right to expand earlier steps below it. Adjacent duplicates are grouped, including repeated status text in the pending message, and the “查看工作或取消” (view or cancel job) link remains available.

On completion, the chat displays a single result with its explanation and named download links. The “處理過程” (processing history) button above it starts collapsed. Status-only lines such as “工作狀態：部分完成” are hidden, including when an existing chat is reopened. The appended “查看工作、下載與確認操作” and “下載檔案 1、2…” links disappear once the result provides its own named downloads.

While processing, the UI remembers whether the user expanded the history. It collapses once on completion and can then be expanded manually. Reloading the chat starts with the history collapsed. Long status lines occupy one line when collapsed and wrap when expanded. The native button retains its keyboard and `aria-expanded` behaviour.

The integration uses the Open WebUI 0.12.4 StatusHistory component and its existing `/static/loader.js` and `/static/custom.css` entry points. Existing custom JavaScript and CSS appear first in the response. The packaged frontend bundle and database history are preserved.

| Collapsed | Expanded |
| --- | --- |
| ![Latest processing status](collapsed.png) | ![Earlier steps below the latest status](expanded.png) |

| Completed result | History after completion |
| --- | --- |
| ![A single completed result](completed-collapsed.png) | ![Completed processing history after expansion](completed-expanded.png) |

These screenshots came from an isolated chat on development host A. The test ran without model or document jobs, and the chat was removed afterwards.

Nine related tests passed. Ten scenarios were also exercised on the actual WebUI chat page using native socket events, covering the initial collapsed state, mouse expansion, grouping adjacent duplicates, preserving expansion during live updates, collapsing with the keyboard, displaying completed answers and reloading. The browser reported no JavaScript errors. Only the response sent to the test browser marked the upgrade notice as read, preserving user settings.

Run `tests/status_history_browser.py` for native browser validation using A's isolated development settings. See the [development results](../status-history-ui-dev-validation-2026-10-27.json), [initial deployment](../status-history-ui-production-validation-2026-10-27.json) and [completion update](../status-history-ui-completion-production-validation-2026-10-27.json).
