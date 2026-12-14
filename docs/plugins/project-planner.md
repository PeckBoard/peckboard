---
title: Project Planner
parent: Plugins
nav_order: 23
---

# Project Planner

Project Planner builds a project definition by interview: a slideshow asks batches of independent, pointed questions, one per slide, and writes the answers into the repo's definition files. It launches from a repo's row in the folder's repo browser, and each repo's interview runs independently.

![The Project Planner start slide: a model picker, an optional topic field, and the Begin the interview button]({{ "/assets/screenshots/plugins/project-planner.png" | relative_url }})

A dedicated temporary agent session generates the slides in batches of up to ten. Every slide is exactly one question — fill-in-the-blank or multiple choice with two to five options, each carrying a one-sentence justification naming its trade-off — plus a short _why_ explaining what the question decides, and sometimes a small mermaid diagram picturing the problem. You answer a batch slide after slide (the chip shows _Question 2 of 5_) with no wait in between. The questions in a batch never depend on each other: a follow-up such as "what should X do?" waits in the pending-question queue until you have answered whether you want X at all, and is dropped if you didn't pick it. The interview establishes purpose and goal before anything else; only then does it move to users, stories, flows, architecture, technology, deployment, and monitoring.

The definition is split so no question has to read all of it. `PROJECT_DEFINITION.md` at the repo root holds the purpose, the goals, and a generated index linking one file per section under `project-definition/` — users and stories, flows, architecture, technology, deployment and operations, open questions — each with a one-line summary. Every section file opens with a header saying it depends on `PROJECT_DEFINITION.md`. Each turn the agent gets only the root index, plus the sections the batch's answers belong in; it reads any other section only when a question needs it. A definition written as a single file by an earlier version is split by its headings on the next start, with nothing dropped.

The five MCP tools (`project_planner_ask`, `project_planner_queue`, `project_planner_write_definition`, `project_planner_read_section`, `project_planner_finish`) are the private channel between the interview session and the slideshow — they refuse any caller except the folder's own planner session, and the slideshow never sees chat text.

Once you have answered the last slide of a batch, the agent writes every answer into its section in one run — one requirement per answer, added or amended — and the slide's progress trail shows what changed. **View definition** lists every definition file — the root first, then each section, unwritten ones marked — and shows the one you pick; links in the index jump to their file. When the repo's code already answers a question, the slide proposes that answer with evidence naming where the code shows it, for one-click confirmation. A watchdog nudges a stalled generation twice, then fails the interview with an explicit message rather than leaving the slideshow hanging.

<details markdown="1">
<summary>Hooks, capabilities, and prerequisites</summary>

Hooks: `mcp.tool.invoke`, `http.request.before`, `http.request.authed`. At install it asks for its own store, to list models, to read, create, and start sessions and set their system prompt, to clear the interview session's context before each question batch (session control), to read and write files in the folder, and to act as the signed-in user on its page.

It needs at least one configured AI account with an available model (the highest tier is preselected — planning benefits from the strongest model), a folder containing a git repo, and write access to the repo root. Mermaid is bundled with the plugin and unpacked by the browser; a browser without `DecompressionStream` (older than Chrome 103, Firefox 113, or Safari 16.4) shows diagrams as a styled text block. No settings — the model is picked per run on the start slide.

</details>
