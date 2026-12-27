# redoxfs downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `581378a4d6f4e2750478c1d010a65cdaca24cf03`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-unmount-on-sigterm.patch) | unmount-on-sigterm | a42dd50a2 |
| [2](002-fmap-cache.patch) | fmap-cache | d662918ba |
| [3](003-read-cache.patch) | read-cache | 3c3d0971a |
| [4](004-truncate-last-record.patch) | truncate-last-record | 64f43f095 |
| [5](005-record-cache.patch) | record-cache | 64f43f095 |
| [6](006-utimens-now-omit.patch) | utimens-now-omit | efe8ede52 |
| [7](007-fifo.patch) | fifo | f4ee751f5 |
| [8](008-fmap-private-write.patch) | fmap-private-write | e7a3a6cf3 |
| [9](009-lock-release-on-close.patch) | lock-release-on-close | 4ebc1982b |
| [10](010-fmap-reserve-file.patch) | fmap-reserve-file | 2f51be774 |
| [11](011-deferred-commit.patch) | deferred-commit | a33e1c285 |
| [12](012-deferred-metadata.patch) | deferred-metadata | 9a6cccb21 |
| [13](013-deferred-lazy-alloc.patch) | deferred-lazy-alloc | 4443f3b2f |
| [14](014-fmap-keep-released.patch) | fmap-keep-released | 4ad8dc7b5 |
| [15](015-fmap-sync-eof.patch) | fmap-sync-eof | 4ad8dc7b5 |
| [16](016-pending-request-caches.patch) | pending-request-caches | 892d3ef63 |
| [17](017-fmap-release-budget.patch) | fmap-release-budget | babec088a |
| [18](018-alloc-replay-runs.patch) | alloc-replay-runs | cc0e4669f |
| [19](019-symlink-loop.patch) | symlink-loop | d4b37ec1e |
| [20](020-colon-names.patch) | colon-names | 5e9ad275c |
| [21](021-symlink-create.patch) | symlink-create | 5f635d5a3 |
| [22](022-fifo-identity.patch) | fifo-identity | 63efaddb5 |
| [23](023-dir-mtime.patch) | dir-mtime | 88ae0a696 |
| [24](024-creat-dir-eisdir.patch) | creat-dir-eisdir | 50672115f |
