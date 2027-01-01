# Ordinary wallpaper source revisions

The ordinary desktop wallpaper and the existing matching visual loader share
one wallpaper cache. A selected name alone is not the identity of its
pixels. Replacing a selected PNG at the same pathname must not reuse the old
decoded picture, GPU texture, or sampled backdrop under a new revision.

The prior synthetic characterization showed C2 from the new file and C1
from both visual consumers after a real same-path file-watch event. The
prototype tests separately qualified the practical regular-file metadata
identity and its pre-decode, post-decode and adoption checks.

## One observation and its lifetime

At an ordinary image selection, relevant file notification, or existing
request/completion boundary, observe the selected regular file: canonical
path, device/inode, length, mtime and ctime (seconds and nanoseconds). A
missing/nonregular file is unavailable, not a revision with zero metadata.
Aliases resolving to the same regular file produce the same metadata
observation, but `PictureKey` binds that observation, the original selected
decoder pathname, and exact device pixel extent. Distinct selected names
may have different extension-guided decoding semantics and need not share
a key. Decode uses the original name and validates that name before and
after reading, not merely the canonical target.

The selected path, desired revision and actual shown picture are distinct.
Equal observations coalesce. An unavailable desired image is distinct from a
color/no-image selection. During same-selection pending or failure, retain
the old usable ordinary picture and associated sample; use the existing
opaque fallback if no usable picture exists. A new confirmed picture alone
advances the shown identity. The local disk encoding includes its format
version and unambiguous native path bytes; it does not re-stat a retained key.

There are no content scans, per-frame filesystem probes, polling timers, new
authority or changes to the user's actual session. This is a practical change
observation, not an authenticated content identity or a guarantee against
arbitrary adversarial file changes that restore all observed metadata.

## Source boundaries

| Owner | Contract |
| --- | --- |
| `wallpaper_revision.rs` | Shared private source observation and exact picture key. Worker disk/decode operations check the requested revision before and after reading; the owner checks the selected name again before adoption. |
| `wallpaper_cache_files.rs` and `wallpaper_cache.rs` | Disk payload, in-memory MRU, in-flight decode and shown/pending retention use the same captured identity. A stale decode result cannot populate a new key. Existing disk cache format/version invalidation, privacy of staging, no-global-clear bounded trimming, weak requests and renderer ownership are retained. |
| `wallpaper.rs` | Ordinary selected image FileWatch feeds one effective source observation in the existing owner. On real change, reload through the existing generation-scoped path. Pending/shown and bar sample keys are captured, not derived by re-statting a shown path. Revalidate after asynchronous sampling as well as decode; keep old identity during incomplete/failing replacement. A stale synchronous callback may queue one coalesced owner-loop observation; it cannot recursively reload or repost from within that observation. Managed phase selection, existing sleep policy, output handling and appearance transport remain distinct. |
| Existing matching visual loader | Its existing unblocked FileWatch and shared loader may request the new revision before or after the desktop's event; the common cache identifies the same observed source/extent. No secure container code, blocked watcher gate, authorization, lock/auth/input/capture policy, fallback or overlay contract is changed. Existing visual-node replacement/fallback behavior during this loader's own watch delivery is preserved; this is not a claim to eliminate that loader's independent visual rebuilds. |
| `LaunchpadWallpaper` | Its existing background-change subscription uses the owner's observed picture key and same cache. An obsolete shrink/decode cannot replace a newer visual; the same-selection usable picture survives a failed replacement. No new UI or data source is added. |

The ordinary watcher is installed on the selected name's live parent, scoped
to the ordinary wallpaper owner. Direct regular-file creation,
replacement/removal/recreation with that same parent is the target.
The original decoder name is preserved for explicit requests, but alias
target changes outside the watched parent or replacement of the watched
parent are not verified automatic-watch cases. Do not infer them from
canonicalization or install a polling workaround.

## Qualification and scope

- Private typed contract tests: actual regular-file replacement with
  preserved size/mtime, immutable old key, nanosecond key differences, alias
  and extent distinctions, missing/recreation, actual PNG pre/post/adoption
  staleness; actual extensionless SVG with a `.svg` alias and retarget
  during the read preserves decoding semantics and rejects the stale key.
- Real ordinary cache control: old request completed after replacement cannot
  populate its stale key or return its picture, new request reads the new
  image, repeated current request reuses the exact key. A private
  ordinary owner fixture exercises the synchronous stale-key rejection and
  bounded coalesced owner observation separately from native watch delivery.
- `wallpaper_same_path` fixture: actual FileWatch delivery for C2 with
  unchanged mtime, positive ordinary and matching existing visual loader
  convergence, one shared new software-EGL picture/texture, equal observation
  coalescing, old ordinary picture retained when the selected file is missing,
  same-parent recreation and distinct A→B source control. The visual overlay
  is synthetic and the controller remains Active.
- Existing native disk corruption/trim, expiry/MRU/weak-request, managed
  wallpaper and basic launchpad tests remain relevant; the launchpad fixture
  also checks a same-name replacement of a synthetic PNG and unchanged key
  handling, alias-selection supersession, unavailable selected alias
  retention and explicit alias retargeting.

The synthetic fixture cannot prove real login/lock/unlock continuity,
physical output or display ownership handoff, scanout, or energy
performance. It does not add authentication, capture or file-access
permissions.
