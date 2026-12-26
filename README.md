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

> **About `lore-client-boards`**: An MIT-licensed fork of [`ArnoChenFx/lore-client`](https://github.com/ArnoChenFx/lore-client) that adds integrated, repository-scoped **Kanban Task Boards**, **automatic `loreserver` metadata sync**, and **Unreal Engine / DCC binary asset claim tracking** for game teams and AI coding agents using [EpicGames/lore](https://github.com/EpicGames/lore). `lore_adapter.rs` remains unmodified so the client stays drop-in compatible with standard `loreserver` deployments and clean upstream rebases.

## Fork Additions: Workspace Task Boards & Asset Claim Tracking

`lore-client-boards` adds an integrated **`Board`** tab right beside `Browse | History | Changes`:

- **Automatic Two-Way Collaborator Sync (`v0.3.1+`)**: Creating, moving, editing, or deleting a card syncs across collaborators in the background through `loreserver` shared repository metadata (`boards.card.<ID>` and `boards.tombstone.<ID>`) using Last-Write-Wins timestamps—no commit spam or working-tree conflicts required. The board listens to live repository notifications with an 8-second visible-tab poll (`Synced` / `Syncing…` / `Local` / `Offline`) and falls back to local disk files when offline or working in a local-only repository.
- **Local Disk Mirror & AI Coding Agent Sync**: Every card mirrors atomically as a tab-indented UTF-8 JSON file in `<repo_root>/.boards/cards/<ID>.json`. If a local CLI or IDE agent creates or edits a `.json` card on disk, the client detects the newer file modification time, normalizes the card, updates the Kanban columns, and pushes it to `loreserver`.
- **Clean Working Tree (`1-Click .loreignore`)**: When `.boards/` files appear in `Changes`, the board header surfaces a 1-click **`Ignore .boards/`** action to add `.boards` to `.loreignore` so card mirror churn stays out of code and asset commits. Opening a repository without cards leaves the disk untouched until the first card is created or pulled.
- **Priority Triage, Filtering & Archiving (`v0.3.2+`)**: Cards carry `critical`, `high`, `medium`, or `low` priority and sort automatically by priority then `updatedAt` inside each column. Filter by search (`/`), Epic, Assignee (`All`, `Mine`, `Unassigned`, or collaborator), current branch, and `Archived (N)`, with 1-click `Reset` and `Archive Done` cleanup. Keyboard shortcuts: `N` new card, `/` search, `Esc` clear search.
- **Interactive Markdown Checklists (`- [ ]` / `- [x]`)**: Render checklist progress badges (`done/total`) directly on cards and toggle items interactively inside the card editor with a `+ Checklist Item` helper.
- **Unreal Engine, DCC, VFX & Audio Binary Claims + Two-Way Lore Locks**:
	- Cards claim repository-relative paths in `claimedPaths` (legacy `claimedUassets` accepted automatically). Overlapping claims across active, non-archived cards (`todo`, `in_progress`, `review`) raise inline warnings before two contributors edit the same binary file.
	- **1-Click Claim Modified** pulls modified engine/DCC/audio binaries (`.uasset`, `.umap`, `.hip`, `.hipnc`, `.hda`, `.blend`, `.fbx`, `.glb`, `.gltf`, `.obj`, `.usd`, `.usda`, `.usdc`, `.usdz`, `.psd`, `.kra`, `.spp`, `.sbsar`, `.mb`, `.ma`, `.max`, `.c4d`, `.wav`, `.ogg`, `.bank`, `.exr`, `.hdr`, `.png`, `.tga`), plus a dropdown to add any modified repo-relative file from `Changes`.
	- **Two-Way Lore File Locks**: Live lock ownership badges distinguish your locks from external collaborator locks, with 1-click **Lock** and **Unlock** actions directly on active cards.
	- **Commit Subject & Agent Rules Helpers**: 1-click **`Copy Commit Subject`** (`<ID>: <title>`) on cards/dialog and **`Agent Rules`** copy button to paste into `AGENTS.md` / `CLAUDE.md`.
- **Smart Repo Prefixes**: Continues a repository's existing `<PREFIX>-001` numbering automatically, or derives a 2–5 letter prefix from the repository name (`TASK-001` fallback).
- **Signed In-App Auto-Updates**: Windows NSIS `*-setup.exe` installs from [GitHub Releases](https://github.com/AminYabut/lore-client-boards/releases/latest) support signed over-the-air updates directly from **Client Settings → Check for Updates**.

### Card JSON Schema (`<repo_root>/.boards/cards/<ID>.json`)

Card files are UTF-8 JSON indented with literal tabs (`\t`):

```json
{
	"id": "GAME-001",
	"title": "Tune character sprint blendspace transitions",
	"epic": "Gameplay",
	"status": "in_progress",
	"priority": "high",
	"assignee": "Alex",
	"branch": "feat/movement-polish",
	"claimedPaths": [
		"Content/Characters/Hero/ABP_PlayerCharacter.uasset",
		"Content/Characters/Hero/BP_PlayerCharacter.uasset",
		"SourceArt/Characters/Hero_Rig.blend"
	],
	"notes": "Verify slope-warping transition into crouch.\n- [x] Blendspace curves tuned\n- [ ] Check 120 FPS air control",
	"updatedAt": 1798277640000
}
```

| Field | Required | Description |
| :--- | :--- | :--- |
| `id` | Yes | Matches filename `<ID>.json` (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`). |
| `title` | Yes | Single-line summary (`1–240` bytes). |
| `status` | Yes | `"todo"`, `"in_progress"`, `"review"`, or `"done"` (reader also accepts `"in-progress"` / `"inProgress"`). |
| `priority` | No | `"critical"`, `"high"`, `"medium"` (default), or `"low"`. Controls per-column sort order. |
| `archived` | No | Boolean (default `false`, omitted on disk when `false`). Archived cards are hidden by default and excluded from active asset claim collisions. |
| `epic` | No | Grouping label (`0–160` bytes) used by the Epic filter dropdown. |
| `assignee` | No | Developer name or AI agent handle (`0–160` bytes; prefills from Lore commit identity). |
| `branch` | No | Associated Lore branch name (`0–160` bytes; supports 1-click active-branch filtering). |
| `claimedPaths` | No | Repo-relative forward-slash paths (up to `256` entries; Unreal, DCC, VFX, audio, or any file). Reader also accepts legacy `"claimedUassets"` alias. |
| `notes` | No | Multi-line implementation notes or `- [ ]` / `- [x]` checklists (`<= 3,072` UTF-8 bytes; total compact card JSON payload capped at `4,096` bytes to fit `loreserver` metadata limits). |
| `updatedAt` | No | Unix epoch milliseconds (stamped automatically on save or disk-edit promotion). |

### Drop-In `AGENTS.md` / `CLAUDE.md` Snippet

Paste this into your game repository's agent instructions so local AI coding agents coordinate tasks and binary locks with the team:

```markdown
## Task Board & Binary Asset Claims (`.boards/cards/`)
- Tasks and binary asset claims mirror locally in `.boards/cards/<ID>.json` (one UTF-8, tab-indented JSON file per card) and sync to `loreserver` shared repository metadata (`boards.card.<ID>`, `boards.tombstone.<ID>`) automatically when the Board tab is open.
- Before modifying any binary engine/DCC/audio asset (`.uasset`, `.umap`, `.blend`, `.hip`, `.usd`, `.fbx`, `.psd`, `.wav`, etc.), scan `.boards/cards/*.json` where `"status"` is not `"done"` and `"archived"` is not `true` to check `"claimedPaths"` (legacy alias `"claimedUassets"`) for active claims.
- Track active work by creating or updating `.boards/cards/<ID>.json` (`id`, `title`, `epic`, `status` in `todo|in_progress|review|done`, `priority` in `critical|high|medium|low`, `assignee`, `branch`, `claimedPaths`, `notes` <= 3072 UTF-8 bytes with `- [ ]` / `- [x]` checklists, `updatedAt`). Total compact JSON payload must stay <= 4096 bytes.
- Mark completed cards `"status": "done"` (and optionally `"archived": true`) to release claimed binary paths.
```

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
