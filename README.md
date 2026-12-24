<div align="center">
  <img src="assets/app-icon.svg" alt="Lore Client app icon" width="112" height="112">
  <h1>Lore Client</h1>
  <p><strong>A visual desktop workspace for <a href="https://github.com/EpicGames/lore">Epic Games Lore</a>.</strong></p>
  <p>Explore revisions, prepare changes, and manage large game projects and binary assets in one focused workspace.</p>
  <p>
    <img src="https://img.shields.io/badge/status-preview-d99a2b" alt="Project status: Preview">
    <img src="https://img.shields.io/github/package-json/v/ArnoChenFx/lore-client?color=78a4ff&amp;label=version" alt="Version from package.json">
    <img src="https://img.shields.io/badge/desktop-Tauri%202-24c8d8?logo=tauri&amp;logoColor=white" alt="Desktop framework: Tauri 2">
    <img src="https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS-59636e" alt="Platforms: Windows, Linux, and macOS">
    <a href="LICENSE.txt"><img src="https://img.shields.io/badge/license-MIT-3f8f6b" alt="License: MIT"></a>
  </p>
  <p>English · <a href="docs/zh/README-zh.md">简体中文</a></p>
</div>

---

## Fork Additions: Workspace Task Board & Asset Claim Tracking

> **`lore-client-boards`** is a public MIT-licensed fork of [**ArnoChenFx/lore-client**](https://github.com/ArnoChenFx/lore-client), created by ArnoChenFx. All upstream Lore Client functionality, architecture, and documentation remain intact below, and `src-tauri/src/lore_adapter.rs` is kept completely unmodified for full wire and workspace compatibility with stock `loreserver` and `lore-client`.

### Highlights

- **Integrated `Board` Tab**: Adds a 4-column Kanban workspace (`To Do`, `In Progress`, `Review`, `Done`) directly beside `Browse | History | Changes`, complete with drag-and-drop, keyboard-accessible column moves, full-text card/asset search, Epic filtering, and current-branch filtering across `en-US` and `zh-CN` in both light and dark themes.
- **Repo-Scoped, Merge-Friendly Storage**: Persists each card as its own atomic, tab-indented JSON file at `<repo_root>/.boards/cards/<ID>.json`. Cards travel naturally with Lore revisions and branches without external databases, `loreserver` plugins, or monolithic JSON merge conflicts. Repositories without cards remain untouched on disk — no `.boards/` directory is created until the first card is saved.
- **Unreal Engine `.uasset` / `.umap` Coordination**: Flags overlapping `claimedUassets` across active cards (`todo`, `in_progress`, `review`) before two contributors or agents edit the same unmergeable binary asset. Includes 1-click **Add modified** claiming from dirty working-tree Unreal assets, direct click-through from modified claimed assets to the `Changes` diff view, and 1-click Lore collaborative file lock acquisition.
- **Dynamic Card ID Prefixes**: Automatically reuses a repository's dominant existing `<PREFIX>-001` convention, or derives a 2–5 uppercase ASCII letter prefix from the repository name (`TASK-001` fallback).

### `.boards/cards/<ID>.json` Schema

Each card lives at `<repo_root>/.boards/cards/<ID>.json` (UTF-8, tab-indented, trailing newline). The `Board` tab automatically reloads `.boards/cards/*.json` whenever the window regains focus or visibility, so edits made on disk by CLI scripts or AI coding agents show up immediately.

```json
{
	"id": "TASK-001",
	"title": "Refine character sprint and air-control responsiveness",
	"epic": "Gameplay",
	"status": "in_progress",
	"assignee": "Alex",
	"branch": "feat/player-movement",
	"claimedUassets": [
		"Content/Characters/Hero/ABP_PlayerCharacter.uasset",
		"Content/Characters/Hero/BP_PlayerCharacter.uasset"
	],
	"notes": "Validate braking deceleration and jump buffer window at 60 and 120 FPS.",
	"updatedAt": 1735056000000
}
```

- **Required fields**: `id` (1–64 ASCII letters, digits, hyphens, or underscores, matching the `<ID>.json` filename stem) and `title` (non-empty, up to 240 bytes), plus `status`.
- **Accepted `status` values**: Canonical `"todo"`, `"in_progress"`, `"review"`, `"done"`. For smooth hand/agent authoring, the parser also accepts `"Todo"`, `"TODO"`, `"inProgress"`, `"in-progress"`, `"In Progress"`, `"Review"`, `"REVIEW"`, `"Done"`, and `"DONE"`.
- **Optional fields**: `epic`, `assignee`, `branch`, `claimedUassets` (normalized to repo-relative `/` paths and deduplicated case-insensitively), `notes`, and `updatedAt` (Unix epoch ms; defaults to `0` if omitted by an agent and stamped automatically when saved from the UI).

### Copy-Paste `AGENTS.md` / `CLAUDE.md` Snippet for Your Lore Repo

Drop the snippet below into your project's `AGENTS.md` or `CLAUDE.md` so AI coding agents coordinate tasks and binary Unreal asset claims alongside human teammates:

````markdown
## Task Board & Unreal Asset Coordination (`.boards/cards/`)

- Task cards are stored one file per card at `.boards/cards/<ID>.json` (tab-indented JSON).
- Before modifying any `.uasset` or `.umap` file, scan `.boards/cards/*.json` for cards whose `status` is `"todo"`, `"in_progress"`, or `"review"` to ensure none of your target asset paths appear in another active card's `claimedUassets`.
- Claim work by creating or updating `.boards/cards/<ID>.json` with `"status": "in_progress"`, your agent identifier in `"assignee"`, the active branch in `"branch"`, and repo-relative forward-slash paths (e.g. `"Content/Characters/Hero/BP_PlayerCharacter.uasset"`) in `"claimedUassets"`.
- Move `"status"` to `"review"` or `"done"` when finished so claimed binary assets are released for other contributors.
````

---

![History in the default compact workspace](docs/img/lore-client-revision-history-dark.png)

## Get started

1. Download [Lore Client for Windows, Linux or macOS](https://github.com/ArnoChenFx/lore-client/releases). The desktop app includes Lore.
2. Open a local repository, initialize an existing folder, or connect to a Lore server to clone a project.
3. Choose **Browse** to inspect local files, **History** to review revisions, or **Changes** to prepare your next commit.

## Find your way around

Switch repositories by name or local path from **Current repository**. Drag entries to keep your most-used projects together. Sync and Push show how many revisions are waiting in each direction.

The workspace starts with two panes. Open **Current branch** to find branches and tags, or pin both trees on the left from **View → Show branches and tags sidebar**. Pinning hides the branch dropdown. Collapse the sidebar to bring it back. The app remembers your layout, column choices, language and theme.

[See the repository picker and sidebar controls](docs/en/manual/03-workspace-and-navigation.md)

## Browse files and preview assets

Browse the local folder tree, preview a file, check its history or open it in its default application. Jump from a modified file to its diff in **Changes**.

![Browse a sample project with both navigation trees pinned](docs/img/lore-client-browse-en.png)

Preview textures, models, audio, fonts, PDFs and archive contents. Inspect supported Unreal, Unity, Godot and Blender assets without launching their editors. Explore file dependencies, choose a selective sync view and manage layers and linked repositories.

## Review and commit changes

Stage files or folders, compare changes in the built-in viewer or an external tool, and create a revision. Check collaborative locks before editing shared assets. Resolve conflicts in the app or use a configured merge tool.

![Staged and unstaged files alongside the selected diff](docs/img/lore-client-local-changes-light.png)

## Explore history and manage branches

Follow the current branch or switch to the topology graph to trace merges. Inspect authors, messages, changed files and complete revision trees. Compare branches, cherry-pick or revert revisions, and tag important milestones.

![Local and remote branches alongside the revision file tree](docs/img/lore-client-branch-overview-dark.png)

## Work with your team

Browse remote projects, publish a local repository and follow long operations in one place. Manage signed-in identities in **Client Settings → Accounts** and choose a different account for each repository. **Repository → Settings** contains the current project's server, sync rules and maintenance tools.

Lore Client is in preview. Verify important workflows before using it with production repositories.

## Documentation

- [User manual](docs/en/manual/README.md)
- [Developer guide](docs/en/DEVELOPMENT.md)
- [中文说明](docs/zh/README-zh.md)
- [中文使用手册](docs/zh/manual/README.md)
- [中文开发者指南](docs/zh/DEVELOPMENT.md)
