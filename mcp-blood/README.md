# Shadowroom MCP server in Blood

An MCP server on standard input and output, written in Blood. It works in one of two ways:

- **With the desktop.** Without `--folder` it controls the running desktop (`desktop-blood/`) of the same user. What a call changes shows in the window at once.
- **With one folder.** With `--folder` it works through the Blood engine (`engine-blood/`), without the desktop. It then opens no network connection.

## Build and connect

```bash
BLOOD=/path/to/blood mcp-blood/build.sh /absolute/path/shadowroom-mcp
```

`live_tools.blood` is a copy of the desktop's file with another namespace. The build compares the two and stops when they differ.

```json
{"mcpServers":{"shadowroom":{"command":"/absolute/path/shadowroom-mcp"}}}
{"mcpServers":{"shadowroom":{"command":"/absolute/path/shadowroom-mcp","args":["--folder","/path/to/photos"]}}}
```

| Option or variable | Meaning |
| --- | --- |
| `--folder DIR`, `SHADOWROOM_MCP_FOLDER` | The only photo folder of the session, with its subfolders. Without it, calls go to the running desktop. |
| `SHADOWROOM_CONFIG_DIR` | The desktop's configuration folder. Otherwise `shadowroom-blood` in `XDG_CONFIG_HOME` or `~/.config`. |
| `--export-folder DIR` | Allows `export_picks` and `export_xmp`, below this existing folder only. Needs `--folder`. |
| `SHADOWROOM_ENGINE` | The standalone server accepts an absolute engine path, then defaults to the adjacent engine or one in `PATH`. The installed aliases and `shadowroom --mcp` always select their own build’s engine. |
| `SHADOWROOM_STATE_DIR` | Passed on to the engine: where decisions are stored. |
| `--mcp` | Accepted and ignored, so existing client settings keep working. |
| `--tools` | Prints the tool definitions, for the desktop or, with `--folder`, for the folder. |

## Tools with the desktop

| Purpose | Tools |
| --- | --- |
| Reading | `workspace_state`, `library_list`, `photo_get`, `settings_get`, `cache_stats` |
| Decisions | `rate`, `flag`, `label`, `trash` (the app's own Trash), `undo`, `redo` |
| Window | `select`, `view`, `zoom`, `pin`, `filter`, `group`, `settings_set`, `theme_import`, `command`, `quit` |
| Folder | `import` (opens a folder), `cancel_import`, `duplicates` |
| Copies | `export_picks`, `export_xmp` |
| Cards | `ingest_scan`, `ingest_plan`, `ingest_start`, `ingest_status`, `ingest_pause`, `ingest_resume`, `ingest_cancel`, `ingest_dequeue`, `ingest_clear_queue`, `ingest_retry_failed`, `ingest_history`, `ingest_mark_imported`, `eject` |
| Network libraries | `remote_host_add`, `remote_host_remove`, `remote_hosts`, `remote_status`, `remote_connect`, `remote_disconnect`, `remote_cancel`, `remote_roots`, `remote_index`, `remote_sync`, `remote_open` |

- The server reads the desktop's address and key from `automation.json` for each call, so it finds a desktop that was restarted. It refuses a file that others can read, a link, and any address other than `127.0.0.1`.
- Saves, exports, scans and imports are accepted first. `workspace_state` and `ingest_status` say when they are done. Read them before repeating a change that got no answer.
- An older engine without in-app Trash, `import-only`, `import-plan`, `import-history`, `sequence` or `mark-imported` refuses what needs them.
- `duplicates_only` works together with the other filters, but not with `trash`. An import takes up to 16 backup folders.
- `ingest_mark_imported` ends the current plan. Marking copies nothing and is not proof that a copy exists.
- `eject` takes only the mount folder of a card or drive that the engine lists, and uses `gio`.

### Network libraries

- Only `remote_connect`, `remote_index` and `remote_sync` start ssh, one request at a time for all hosts. Nothing connects when a host is added or when the desktop starts. The desktop runs `shadowroom-remote`, or the program in `SHADOWROOM_REMOTE`.
- `ssh_alias` is a name from `~/.ssh/config`. Ports, keys and other ssh options belong there: `extra_ssh_args`, `local_program` and `local_args` of the Rust server are not accepted. `remote_command` is required and must be `shadowroom-remote serve --stdio --no-discover --root /approved/folder`.
- Order: `remote_host_add`, `remote_connect`, `remote_roots`, `remote_index`, and `remote_status` in between. `remote_open` and `remote_connect` with `offline` use what was saved before, without ssh.
- The desktop shows 1000 photos of a root at a time. `remote_open` with `offset` shows the next ones; `next_offset` in `remote_status` says where they start. Photo IDs end with every `remote_index`, `remote_sync` and `remote_open`.
- An open network library is read-only. Stars, flags and labels are saved on this computer only. Trash, export, duplicates, grouping, folder filters and card imports are refused until `remote_disconnect`.

### Different from the Rust server

- `remote_host_add` does not connect, so its answer says `offline` and not `checking`. `remote_roots` lists `id` and `label` only, and there is no `hello`, `progress` or `revisions`.
- `theme_import` refuses a theme with the name of a built-in one.
- `settings_set` has no `interface_font`, `theme_light`, `theme_dark`, `peaking_*`, `*_budget_mb`, `auto_discover_drives`, `show_getting_started`, `ingest_on_insert`, `ingest_library_root`, `ingest_job_codes`, `ingest_time_group_minutes`, `eject_after_ingest`, `ingest_notify`, `ingest_include_videos`, `export_video_folder`, `ingest_volumes` or `ingest_presets`, and `theme_mode` has no `zed`. Panel widths start at 196 and 288. New here: `show_histogram`, `text_size` and `thumbnail_size`.

## Tools with one folder

Names, arguments, limits and error codes follow the Rust server.

| Tool | Difference from the desktop |
| --- | --- |
| `workspace_state` | Folder, counts, filter, selection, undo depth and warnings only |
| `library_list` | Photos and videos. Offset 0 reads the folder again; later pages use that reading |
| `photo_get` | Metadata from the engine; `taken` is text and there is no preview state |
| `select`, `filter` | Belong to this session. No `trash` filter. `duplicates_only` shows the last scan set by set, and is off again when a `filter` call leaves it out, as on the desktop |
| `rate`, `flag`, `label` | One engine run and one transaction per call: all photos are saved or none. Only the named field is written |
| `undo`, `redo` | This session's changes, at most 100, each as a whole. Only the fields of that change are restored. Refused when one of them was changed elsewhere since |
| `command` | `next`, `previous`, `next_group`, `previous_group`, `next_unreviewed`, `previous_unreviewed`, `select_all`, `refresh`, `reset_decision` |
| `duplicates` | `scan` waits for the result, up to 5 minutes; no `cancel` |
| `group` | Groups the whole folder once and waits, up to 5 minutes. Starts `off` with 2000 ms and 8; nothing is stored as a preference |
| `export_picks`, `export_xmp` | Only with `--export-folder`; wait for completion |

Not available with `--folder`: `view`, `zoom`, `pin`, `trash`, `settings_get`, `settings_set`, `theme_import`, `import`, `cancel_import`, `cache_stats`, `quit`, and all `ingest_*`, `eject` and `remote_*` tools.

## Limits with one folder

- Photo IDs are valid for one session. They are not catalog IDs.
- An open desktop shows changes after it reads the folder again.
- Decisions need an engine with `apply` (see `shadowroom-engine features`). An older one is refused, and nothing is changed.
- Stars, flag and label are independent: a call leaves the other two as they are, even when another program changes them at the same moment. If two programs set the same field of the same photo, the later one counts. `undo` checks for this first, but a change in the moment between that check and the save is overwritten.
- One call is also one step for the engine's own `undo`, which covers all programs. The `undo` tool here covers this session only.
- Saving stops after 45 seconds. If the engine ends without an answer, the server reads the folder again and reports success only if every decision is there.
- `workspace_state.groups` lists the first 200 groups of two or more photos, as on the desktop. `group_count` includes single photos, `stack_count` does not. `next_group` steps through all groups, single photos included, and stays where it is after the last one.
- New or changed photos are not grouped until `group` is called again; photos that are gone leave their group. `visual` and `burst` read every picture on each call, because hashes are not kept.
- Duplicate results end (`phase` is `stale`) when one of the files changes or goes away. `duplicates_only` then shows nothing until the next scan. Without a scan it shows nothing either.
- One request line is at most 1 MiB, one reply 16 MiB, one call 1,000 IDs. Engine runs have time and size limits.
- Links are not followed below the folder, and `/` is refused.
- The server never changes, moves or deletes photo files. It starts only the engine, with an argument list and no shell.

## Check

```bash
uv run --no-project python mcp-blood/check.py /absolute/path/shadowroom-mcp /absolute/path/shadowroom-engine
```

This uses a new temporary folder and its own state store. It includes engines that fail, end early or meet another program's change while saving, and a stand-in for the desktop. `desktop-blood/live_check.py` tests with the real one.
