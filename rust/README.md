# Kea in Rust

A port of Kea.Web (and the parts of Kea.Core it uses) to Rust, plus more sites. The Rust server
replaced Kea.Web on the Pi on 29 Nov 2026; the C# code stays for history and the parity checks.

- `kea-core`: the sites (`src/sources/`), the shared downloader, file naming, CBZ, PDF and
  stitched-image output.
- `kea-server`: the `kea-web` binary. Same routes, JSON, library layout, `.kea-state/jobs.json`
  format, access rules and settings (`KEA_*` or `Kea__*`, `ASPNETCORE_URLS`) as Kea.Web.
- `parity`: checks the Rust code against the C# code (see below).

## Sites

| Site | Link to paste | How |
|---|---|---|
| webtoons.com | the comic's list page (`.../list?title_no=...`) | page scraping, ported from C# |
| mangago.me | the comic's page (`/read-manga/<name>/`) | no browser: the page's image list is decrypted (AES) with the key read from the site's `chapter.js`; scrambled images are put back tile by tile |
| mangadex.org | the comic's page (`/title/<id>/...`) | the public API, with requests spaced out to stay inside its limits; English chapters |

To add a site, write one file in `kea-core/src/sources/` that implements `Source`, and add one
line to `registry()` in `sources/mod.rs`.

## Build and test

    cargo test --workspace
    cargo clippy --workspace --all-targets -- -D warnings
    cargo build --release -p kea-server      # target/release/kea-web

The image: `docker build -f Dockerfile.rust .` from the repository root.

## Parity checks

Both need the .NET 8 SDK (`DOTNET_ROOT`) next to cargo.

    python3 -I rust/parity/run.py
    python3 -I rust/parity/server.py --cs-dir <published Kea.Web with wwwroot> [--lan-ip <this machine's IP>]

`run.py` runs the C# and the Rust code on the same inputs (`cases.json`, the saved pages and
images in `fixtures/`). `server.py` starts both servers on copies of one seeded library, sends
both the same requests and compares statuses, headers, bodies and the files left behind. Each
lists every difference; the expected ones are listed with their reason in the script.
