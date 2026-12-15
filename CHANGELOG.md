# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added
- Project scaffold: Cargo manifest, MIT license, README, changelog.
- SQLite storage with versioned migrations, WAL mode and incremental
  auto-vacuum; entry IDs from one never-reused counter shared by all histories.
- Settings stored in the database: `history-limit`, `preview-length`,
  `images-support`, `ignore-trailing`, `max-entry-size`.
- Formatting helpers for sizes, local timestamps and previews.
- History store: add with duplicate detection (matching entries move to the
  top and keep their ID), history-limit pruning that spares favourites,
  positions (`#0`/`@0`), replace, copy between histories, search.
- Text normalization: blank text is always skipped; with `ignore-trailing`
  trailing whitespace is stripped and ignored in duplicate checks.
- Images stored as content-addressed files shared between entries, with
  dimensions read from the header only.
- Command line: browse (`history`, `search`, `get`, `get-type`, `select`,
  `history-size`), edit (`add`, `add-image`, `replace`, `replace-image`,
  `merge`, `fav`, `unfav`, `delete`), histories (`list-histories`,
  `switch-history`, `rename-history`, `backup-item`, `backup-history`,
  `empty`, `delete-history`), capture state (`pause`, `resume`, `status`),
  settings and `compact`. Bare `saklasak` lists or stores piped input.
- Socket protocol through which the CLI asks the daemon to update the
  clipboard.
