// Persistent user-defined names for Git worktrees, scoped to the account's workspace DB
// so bindings sync across Web, Windows, Android, macOS, and iOS.
import {
  CLI_BRANCH_LIMIT,
  CLI_NAMED_WORKTREES_LIMIT,
  CLI_WORKTREE_LIMIT,
  CLI_WORKTREE_NAME_MAX,
  normalizeWorktreePathKey,
  type CliGitWorktree,
  type CliNamedWorktree,
} from "../../../shared/cli-agents.ts";
import { id as nextId, now, type CoreStore, type Row } from "../store.ts";

function toView(row: Row, live?: Map<string, CliGitWorktree>, incomplete = false): CliNamedWorktree {
  const pathKey = String(row.path_key);
  const liveTree = live?.get(pathKey);
  const lastUsedAt = typeof row.last_used_at === "number" ? row.last_used_at : undefined;
  return {
    id: String(row.id),
    deviceId: String(row.device_id),
    repoRoot: String(row.repo_root),
    path: String(row.path),
    name: String(row.name),
    ...(liveTree?.branch ? { branch: liveTree.branch } : {}),
    ...(live && !liveTree && !incomplete ? { stale: true } : {}),
    ...(lastUsedAt !== undefined ? { lastUsedAt } : {}),
    createdAt: Number(row.created_at),
    updatedAt: Number(row.updated_at),
  };
}

export class CliWorktreeAliasStore {
  constructor(private readonly store: CoreStore) {}

  /** Named worktrees bound to `(deviceId, repoRoot)`, merged with live `git worktree list` when provided.
   * Active (non-stale) worktrees come first, ordered by most recently used / updated. */
  listForRepo(
    deviceId: string,
    repoRoot: string,
    liveWorktrees?: readonly CliGitWorktree[],
    truncated?: boolean,
  ): CliNamedWorktree[] {
    const repoRootKey = normalizeWorktreePathKey(repoRoot);
    const rows = this.store.all(
      `SELECT id, device_id, repo_root, path, path_key, name, last_used_at, created_at, updated_at
       FROM cli_worktree_aliases
       WHERE device_id = ? AND repo_root_key = ?
       ORDER BY COALESCE(last_used_at, created_at, 0) DESC, updated_at DESC, id DESC
       LIMIT ?`,
      deviceId,
      repoRootKey,
      CLI_NAMED_WORKTREES_LIMIT,
    );
    const live = liveWorktrees
      ? new Map(liveWorktrees.map((entry) => [normalizeWorktreePathKey(entry.path), entry]))
      : undefined;
    const incomplete = truncated === true
      || liveWorktrees?.length === CLI_BRANCH_LIMIT
      || (liveWorktrees?.length ?? 0) >= CLI_WORKTREE_LIMIT;
    const views = rows.map((row) => toView(row, live, incomplete));
    if (!live) return views;
    return [
      ...views.filter((entry) => !entry.stale),
      ...views.filter((entry) => entry.stale),
    ];
  }

  /** Lists all named worktrees, optionally filtered by device. */
  listAll(deviceId?: string): CliNamedWorktree[] {
    const rows = deviceId
      ? this.store.all(
          `SELECT id, device_id, repo_root, path, path_key, name, last_used_at, created_at, updated_at
           FROM cli_worktree_aliases
           WHERE device_id = ?
           ORDER BY COALESCE(last_used_at, created_at, 0) DESC, updated_at DESC, id DESC
           LIMIT ?`,
          deviceId,
          CLI_NAMED_WORKTREES_LIMIT,
        )
      : this.store.all(
          `SELECT id, device_id, repo_root, path, path_key, name, last_used_at, created_at, updated_at
           FROM cli_worktree_aliases
           ORDER BY COALESCE(last_used_at, created_at, 0) DESC, updated_at DESC, id DESC
           LIMIT ?`,
          CLI_NAMED_WORKTREES_LIMIT,
        );
    return rows.map((row) => toView(row));
  }

  /** Looks up the user-defined alias for a specific checkout path on a device. */
  findByPath(deviceId: string, cwd: string): CliNamedWorktree | null {
    const pathKey = normalizeWorktreePathKey(cwd);
    const row = this.store.get(
      `SELECT id, device_id, repo_root, path, path_key, name, last_used_at, created_at, updated_at
       FROM cli_worktree_aliases
       WHERE device_id = ? AND path_key = ?`,
      deviceId,
      pathKey,
    );
    return row ? toView(row) : null;
  }

  /** Binds or updates a named worktree for `(deviceId, path)`. */
  upsert(input: { deviceId: string; repoRoot: string; path: string; name: string }): CliNamedWorktree {
    const name = input.name.trim().slice(0, CLI_WORKTREE_NAME_MAX);
    const repoRootKey = normalizeWorktreePathKey(input.repoRoot);
    const pathKey = normalizeWorktreePathKey(input.path);
    const ts = now();
    const existing = this.store.get(
      "SELECT id, created_at FROM cli_worktree_aliases WHERE device_id = ? AND path_key = ?",
      input.deviceId,
      pathKey,
    );
    if (existing) {
      this.store.run(
        `UPDATE cli_worktree_aliases
         SET repo_root = ?, repo_root_key = ?, path = ?, name = ?, last_used_at = ?, updated_at = ?
         WHERE id = ?`,
        input.repoRoot,
        repoRootKey,
        input.path,
        name,
        ts,
        ts,
        String(existing.id),
      );
      return {
        id: String(existing.id),
        deviceId: input.deviceId,
        repoRoot: input.repoRoot,
        path: input.path,
        name,
        lastUsedAt: ts,
        createdAt: Number(existing.created_at),
        updatedAt: ts,
      };
    }
    const id = nextId();
    this.store.insert("cli_worktree_aliases", {
      id,
      device_id: input.deviceId,
      repo_root: input.repoRoot,
      repo_root_key: repoRootKey,
      path: input.path,
      path_key: pathKey,
      name,
      last_used_at: ts,
      created_at: ts,
      updated_at: ts,
    });
    return {
      id,
      deviceId: input.deviceId,
      repoRoot: input.repoRoot,
      path: input.path,
      name,
      lastUsedAt: ts,
      createdAt: ts,
      updatedAt: ts,
    };
  }

  /** Renames an existing named worktree alias. Returns null if not found. */
  rename(id: string, name: string): CliNamedWorktree | null {
    const trimmed = name.trim().slice(0, CLI_WORKTREE_NAME_MAX);
    const ts = now();
    const existing = this.store.get(
      `SELECT id, device_id, repo_root, path, path_key, name, last_used_at, created_at, updated_at
       FROM cli_worktree_aliases
       WHERE id = ?`,
      id,
    );
    if (!existing) return null;
    this.store.run(
      "UPDATE cli_worktree_aliases SET name = ?, updated_at = ? WHERE id = ?",
      trimmed,
      ts,
      id,
    );
    return toView({ ...existing, name: trimmed, updated_at: ts });
  }

  /** Removes only the alias mapping (never touches the filesystem or git worktree). */
  remove(id: string): boolean {
    const existing = this.store.get("SELECT id FROM cli_worktree_aliases WHERE id = ?", id);
    if (!existing) return false;
    this.store.run("DELETE FROM cli_worktree_aliases WHERE id = ?", id);
    return true;
  }

  /** Records recent usage so frequently used worktrees stay at the top of the picker. */
  touchPath(deviceId: string, cwd: string): void {
    const pathKey = normalizeWorktreePathKey(cwd);
    this.store.run(
      "UPDATE cli_worktree_aliases SET last_used_at = ? WHERE device_id = ? AND path_key = ?",
      now(),
      deviceId,
      pathKey,
    );
  }
}
