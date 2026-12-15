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
