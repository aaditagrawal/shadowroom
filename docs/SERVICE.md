# Background catalog service

`service::start_io(data_dir, initial_settings, initial_import)` returns four handles:

```rust
(
    crossbeam_channel::Sender<IoCommand>,
    crossbeam_channel::Receiver<IoEvent>,
    PhotoSlot, // Arc<Mutex<Option<PhotoDelta>>>
    GroupSlot, // Arc<Mutex<Option<Vec<Vec<i64>>>>>
)
```

The module has no GPUI dependency. The desktop owns optimistic local interaction and polls worker results. SQLite operations, photograph sorting, grouping, drive discovery and export filesystem work run on background threads.

After acquiring the catalog lease, the desktop calls `DesktopCatalog::prepare` so an existing library can open and read its first snapshot while the window and graphics device initialize. A new database waits for first-run detection. The desktop calls `start` after loading settings and recovery state. The worker registers the remote preview provider before publishing remote rows. Dropping the prepared handle cancels startup if the window never opens.

## UI consumption

Drain lightweight events first. `Saved` resolves one successful `Decisions` command, independent of how many photographs it contained. `SaveFailed(message)` resolves one failed command and carries the error. Both are reliable; decrement the pending-save count for either. Acknowledged commits use the catalog's durable decision policy.

Consume at most one photo slot and one grouping slot each UI poll using `try_lock`, taking the owned value only if the lock is available. A photo publication contains complete changed rows in `PhotoDelta.upserts` and removed IDs in `removed`. The service **merges** new deltas into an unconsumed hand-off, with the newest change winning for each ID; it never queues full-library vectors in events. Apply the delta with `snapshot::apply_delta` and the current ID-to-position index, rebuilding that index when the function reports a change. It preserves capture timestamp (mtime fallback), path and ID order, sorting only when a new or moved row requires it. Equal upserts do not trigger UI index/filter/folder rebuilds.

`SnapshotBuilder` retains parsed metadata and its catalog revisions. After the initial read, temporary SQLite triggers record changed photo IDs in the writer's transaction. Rollback undoes those records too. A refresh reads those IDs plus any rows owed to the UI after a withdrawn publication. A different connection, another snapshot reader draining the IDs, or a change to SQLite's `data_version` forces a complete read. A failed read keeps pending IDs for retry. This tracking lives only on the open connection. The initial handoff and a replacement for a withdrawn handoff are published even when empty.

While optimistic decisions remain pending, defer photo-slot consumption. A delta can have been produced before a UI decision reached the writer. The writer withdraws any outstanding hand-off before emitting the corresponding acknowledgement and resends its affected rows from the committed catalog; draining acknowledgements before consuming a delta therefore avoids reverting a local decision or losing unrelated indexing changes. On a failed decision, the next catalog publication restores persisted state and the UI should display the failure.

Open Folder registers its source and commits the first page together. It flushes after 32 new photos, at a smaller requested batch size, or on the first usable photo at or beyond 50 ms. This is a check between photos, so it cannot bound a slow filesystem read. Empty folders are still registered. The first committed page can publish immediately. Later progress normally publishes at most once per second, with a final refresh on completion or cancellation. Explicit refresh requests are coalesced.

An empty startup snapshot tells the UI that loading has finished. An unchanged rescan leaves that signal in place until the UI reads it. Decisions withdraw stale publications and schedule a refresh of the affected rows. Moving a photo into or out of Trash changes the set of photos eligible for grouping. The actor refreshes that set before processing the next command, including a request to group a newly restored photo.

## Work isolation and bounds

The catalog actor accepts up to 1,024 queued commands in FIFO order. It processes finite command/event batches so settings and index progress cannot starve. Callers can use `try_send` for optional hash/refresh commands; user decisions require reliable delivery or a visible failure.

Exports have a separate thread with one active export and one queued export. The actor captures an `ExportPlan` using catalog metadata before dispatch. The plan owns its decision/source snapshot. Destination validation, directory creation, original copying, XMP writing and output syncs occur on the export worker without holding a catalog connection. A full export queue reports an error rather than blocking the decision writer. Settings, ratings, flags, labels and explicit Flush barriers continue while an export is slow. Shutdown completion waits for accepted exports to finish. Only metadata snapshot preparation remains on the actor.

Automation callers can submit `ExportTracked { id, destination, picks, ids }` with their job ID. Reliable `ExportJob { id, state, completed, error }` events report `queued`, `running`, then `completed` or `failed`. The queued event precedes dispatch, so a fast export cannot regress from completed back to queued. A full queue or preparation error emits failed with zero completed files; a partial export reads the machine-readable `catalog::ExportFailure` count and includes the manifest path in its error. Copy-picks counts include verified media and existing sidecars, excluding manifests. The original `Export(destination, picks, ids)` remains available for UI callers without explicit job tracking. Job events describe this live service session; callers retain their job registry and final outcomes.

Grouping has its own thread, a single replaceable input snapshot and a single replaceable output. Inputs contain only the photo fields grouping uses. Incoming hash updates coalesce by photo ID. Streaming work uses a 350 ms debounce. An explicit regroup wakes the worker immediately, including when it is already waiting for hashes. Revision checks discard obsolete results. Grouping off publishes an empty group list and defers building grouping inputs until needed. The UI builds its ID-to-group lookup from the resulting ID lists.

Drive discovery runs independently and replaces one latest drive list when it changes. On Linux it waits for a file system to be mounted or unmounted, and looks again every five seconds only while a removable drive is mounted; elsewhere it always looks every five seconds. Its filesystem enumeration cannot monopolize the decision writer. Automatic imports are queued only for newly observed removable drives with photo folders; enabling automatic discovery clears the observed set and asks for a scan, so existing drives become eligible at once. `CancelImport` clears queued imports and requests cancellation of the active indexer; cancellation completes asynchronously and publishes its final state.

Status, progress, drive and busy telemetry is coalesced or capped at 128 queued lightweight events. Decision acknowledgements, decision errors and critical export/startup/shutdown errors use a reliable lightweight lane and can exceed this telemetry cap. They deliberately cannot block the writer waiting for the UI to drain events. The event queue contains no full-library photo or group snapshots. A UI that sends decisions indefinitely without consuming acknowledgements can accumulate small acknowledgement events; this does not accumulate media or full metadata vectors.

## Shutdown barrier

For asynchronous pre-quit handling, first send `IoCommand::Flush(ack_sender)`. This is a FIFO barrier with the same pending-preferences-save and catalog-checkpoint error semantics, while keeping the service, indexing and export workers alive. A successful acknowledgement confirms all earlier decisions, coalesced hashes and pending preferences reached the flush boundary; later commands continue to work. Intercept window close, await this acknowledgement off the UI thread, and only then request application quit. GPUI's short application-quit hook deadline is insufficient for performing the initial flush itself.

Send `IoCommand::Shutdown(ack_sender)` after the final settings/decision commands. The command is a FIFO barrier: earlier decisions have completed before shutdown begins. The service requests indexing cancellation, waits for that indexer to stop, saves pending debounced settings, and calls `Catalog::flush()` to checkpoint the catalog. It sends `()` only after successful preference/catalog flushing and graceful export-worker termination. Every accepted export, including untracked UI exports and the queued export, reaches its completed/failed result before acknowledgement. Terminal export events are sent before the private completion signal, and the catalog actor joins the export thread before acknowledging Shutdown, so that worker cannot keep writing after a successful close. New exports after a successful Shutdown request are rejected with a reliable failure. While waiting for existing exports, the actor continues saving decisions, hashes and preferences and servicing explicit Flush requests. Repeated Shutdown callers share the eventual completion. A preference/catalog preflush failure emits its error, drops that caller's acknowledgement, and keeps pending work and the actor alive for retry; treat a disconnected/expired acknowledgement as a visible failure, not a successful save.

The application quit handler must await the acknowledgement with a finite deadline before exiting, and surface a timeout or error. Filesystem operations already in progress cannot be forcibly preempted; a disconnected/hung storage device can exceed that deadline. Flush completion is independent of export completion. Shutdown completion is deliberately different: accepted queued exports drain and the active export is awaited and joined. An expired wait must leave the application open or show an explicit failure; it does not authorize exiting while writes continue. An incomplete export never authorizes deleting or altering an original.

Settings parse-error handling belongs to the desktop: do not send replacement settings after loading a malformed file unless it has been backed up or the user explicitly replaces it. An untouched initial preference set is not rewritten at shutdown.

## Validation

Service tests cover decision and preference persistence while an export worker is deliberately blocked, Shutdown deferral through both the active and queued export, worker exit before acknowledgement, FIFO flushing without consuming acknowledgement events, a standalone Flush barrier that saves pending preferences and leaves the actor responsive, replacement of obsolete photo snapshots, sorting before UI delivery, and latest-only background grouping with coalesced hash updates. Tests do not simulate power loss, a stuck kernel filesystem call, vendor hardware, or a terminated external export destination.
