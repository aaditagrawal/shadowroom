# Photograph grouping

A fresh app profile defaults to **Burst**, a 2,000 ms neighbor gap, and dHash Hamming distance 8. Existing saved preferences remain authoritative. `GroupingMode::default()` and `GroupingOptions::default()` are deliberately Off at the library level; the catalog service explicitly supplies the app's current preferences.

## Modes

| Mode | Membership rule |
| --- | --- |
| Off | No stacks in the app. The pure `group_photos` function returns each input ID as a singleton. |
| Time | Connect adjacent timestamps within the gap, regardless of hash. A continuous temporal chain can form a long group. |
| Visual | Require known hashes, a pair within the time gap, and similarity to the preceding group's representative. Unknown hashes remain singletons. |
| Burst | Use temporal neighbors provisionally while hashes are missing; apply pair and representative similarity when available. Bound the whole group's duration and size. |

All modes partition by source device/root and the exact `(folder, camera)` strings before comparing photographs. They additionally separate four timestamp domains: normalized UTC capture times, camera-local capture times, legacy capture times with unknown provenance, and file-modification fallbacks. Equal millisecond integers from different domains cannot establish temporal proximity. Different original EXIF offsets can still group when their UTC instants agree. Within each partition, order is timestamp then input position for ties. The catalog worker preserves both source identity and timestamp provenance. Mixed metadata can conservatively split a real burst; changed camera clocks, copied file modification times, and missing camera metadata can still reduce temporal accuracy.

## Representatives and bounds

Time mode needs only the immediately preceding photograph. Visual and Burst scan backward through at most `max_neighbors` preceding entries, stopping when the time gap is exceeded. The service uses 32 neighbors; the pure function clamps this option to 1–256. A compatible photograph attaches to one preceding group rather than joining several groups through one ambiguous frame.

Each visual-aware group retains a known-hash representative. When a new photograph has a hash, both its proposed neighboring pair and the two groups' representatives must pass the Hamming threshold. The established preceding group's representative is retained; an all-unknown provisional group gets its first representative when a known hash joins. Thus gradual pairwise similarity cannot drift arbitrarily away from that representative, and an unknown preview cannot bridge two known incompatible scenes. Members need not all be mutually similar: this is a representative test, not an all-pairs clique.

Burst additionally permits at most **256 photographs** and a total timestamp span of:

```
clamp(gap_ms * 8, 2,000 ms, 30,000 ms)
```

With the app's default gap, the maximum span is 16 seconds. These are caps on the entire group, not just each neighboring pair. Equal timestamps still obey the 256-photo cap. Visual and Time modes do not impose these Burst-specific total-span/size caps.

Groups and their members are returned in input order, with every input photograph retained, including singletons. Similarity is conservative when there are more temporal neighbors than the comparison cap: a suitable older candidate outside the bounded window can be missed.

## Work and progressive results

The pure grouping function borrows the photo array and allocates indices, union-find state, and ID groups. It does not clone image pixels or load files. Sorting costs O(n log n); the comparison stage examines at most n × k candidate neighbors, with near-constant amortized union-find operations. Additional memory is O(n). There is no whole-catalog quadratic image comparison.

The service runs grouping on a dedicated worker. Each new catalog snapshot or grouping configuration gets an initial result, including an empty result when grouping is turned off. An older computation can finish, but the worker discards its result if the catalog or settings have changed. Notifications coalesce for up to 350 ms from the first wake. The computation and UI update take additional time.

In Burst and Visual modes, the worker splits each sorted stream wherever the time gap exceeds the configured limit. As preview hashes arrive, it recomputes only the affected runs of two or more photographs. A continuous shoot can still require a pass over the whole stream. If the groups and member order stay the same, the worker retains the new hashes and skips copying all the groups to the UI. Off and Time modes retain incoming hashes for later use without regrouping. The desktop also skips rebuilding its group indexes when a fresh result matches the current groups.

The preview pipeline provides the hashes without a separate full-image decode in the indexer. Provisional Burst groups can split as visual evidence arrives, and Visual groups appear as hashes become available. Similar coarse patterns can produce similar dHashes, so a match alone cannot establish that photographs are identical.

Hashes are also persisted as rebuildable metadata in the local SQLite catalog. The actor coalesces updates by photo ID and commits batches when 32 hashes are pending or 300 ms has elapsed; durability barriers flush pending hashes as well. Hash-only writes preserve rating, flag, and color-label columns. A reopened unchanged catalog can therefore group using its existing hashes without decoding those photographs again. New or refreshed source metadata may require new preview hashes. Originals receive no hash/cache writes.

## Verification

Run the grouping regressions and the optional worker benchmark with the project’s development script.

```sh
scripts/dev.sh test-core --lib group
scripts/dev.sh test-core --test grouping_arrival_order --test image_analysis
scripts/dev.sh test-core --lib bench_group_publication -- --ignored --nocapture --test-threads=1
```

Randomized tests compare incremental results and change detection against a full recomputation. Service tests exercise mode changes, catalog replacements, unchanged batches, new group membership, and the coalescing deadline. The benchmark processes 194 batches of 32 hashes on 6,208 synthetic photos whose bursts stay intact. It compares copying all groups after every batch with copying only changed results. It excludes setup, the coalescing wait, decoding, and UI rendering.
