# Aoi

<p align="center"><img src="docs/aoi.png" width="220" alt="Aoi, holding a monocle and a finance binder"></p>

<p align="center"><a href="#download-and-run"><b>Download</b></a> ｜ <a href="https://miyabisun.github.io/bluearchive-aoi/">Guide with animated diagrams (Japanese)</a> ｜ <a href="README.md">日本語</a></p>

Aoi is a free desktop app that reads your Japanese Blue Archive inventory, student progress, and shop stock directly from the screen, then calculates training material needs and daily farming priorities. Just scroll through the in-game lists and Aoi records the counts without manual spreadsheet entry.

It is the sister app to [Rio](https://github.com/miyabisun/bluearchive-rio), a Tactical Challenge assistant. Everything Aoi reads is automatically written to `Documents\Aoi\aoi.yaml`, which Rio, your own scripts, or MCP clients (via Aoi's local HTTP MCP server on `127.0.0.1:4731`) can consume directly.

<p align="center"><img src="docs/intro/1-read.webp" width="720" alt="Aoi scrolls the item list with the mouse wheel and says 覚えたわ (Got it), while in the corner someone is worn out typing counts into a spreadsheet"></p>

| Feature | Summary |
| --- | --- |
| Automatic screen reading | Scroll the item/equipment lists, step through student details, or open shops to record counts and progress. Subsequent upgrades and shop purchases update counts in place |
| Multi-student training planner | Mark target students and goals (Lv, stars, skills, equipment tiers) to aggregate missing materials and simulate covering shortages with choice boxes, eligma, shop stock, and universal blueprints |
| Daily, 2x campaign & month-end priorities | Converts stock into "students worth" of materials and highlights priorities across Bounties, Scrimmages, Schedule, Commissions, Normal/Hard Missions (minimum-AP golden-ratio solver), and month-end shops |
| Transparent game-screen overlay | On Windows (PC client), draws click-through HUD guides over Items, Equipment, Missions, Bounties, Scrimmages, Commissions, Schedule, and Shops—including live read/update counters (`読取 N / 更新 M`), T10 blueprint craftable equivalents (`T10 個分`), and up to 21 reserved Hard students |
| Phone capture & macOS build | Captures the Windows PC client directly, or receives Android (USB / wireless debugging, no `adb` install required) and iPhone (RTMP streaming app) screens on Windows 11 or macOS |
| Automatic YAML export & local MCP | Writes `Documents\Aoi\aoi.yaml` continuously and serves a loopback-only Streamable HTTP MCP endpoint (`http://127.0.0.1:4731/mcp`) |

## Requirements

Aoi reads the **Japanese edition of Blue Archive** (PC, Android, or iOS) and displays UI labels in Japanese.

The simplest setup is **Windows 11** alongside the **PC version of Blue Archive**, with the game window at least **1280 pixels wide** (works in windowed mode on Full HD monitors, including the PC client's default 1280×960 4:3 mode). For mobile clients or macOS, see [Phones and Mac](#phones-and-mac).

## Download and run

1. **[Download Aoi here](https://github.com/miyabisun/bluearchive-aoi/releases/latest/download/bluearchive-aoi-x86_64-pc-windows-msvc.exe)**.
2. Place the executable in a user-writable folder such as Desktop or Documents (avoid `Program Files`, so in-app self-updates can replace the executable).
3. Double-click the file to launch without installation. If Windows SmartScreen shows "Windows protected your PC", click "More info" and then "Run anyway".

To update later, click "≡" at the top right of Aoi and choose `アップデートを確認`, then `更新して再起動`.

## Quick start

1. Start Aoi and Blue Archive in either order.
2. Open the in-game Item and Equipment lists sorted by `デフォルト` ascending (`≡↑`), pausing briefly after each scroll step down to the bottom. On the Windows PC client, a `読取 N / 更新 M` plate above `保有数` shows confirmed reads and updates for that visit and resets when you leave the screen.
3. Open any student's `基本情報` tab and step through your roster with `<` / `>`, pausing ~1 second per student. Scroll through the shops you want tracked as well.
4. Check `育成` on the students you want to raise in the `生徒` tab, then open the `育成` tab to inspect total required materials, shortages, and box/shop procurement options.
5. Open the `お仕事` tab—or visit Items, Equipment, Missions, Bounties, Scrimmages, Commissions, Schedule, or Shops in the Windows PC client—to see color-coded stock and live screen overlays.

<p align="center"><img src="docs/shots/items.png" width="560" alt="Aoi's Items tab showing read items with icons and counts"></p>

<p align="center"><img src="docs/shots/plan.png" width="560" alt="Aoi's Plan tab showing target settings, needed vs. held counts, and shortages in red"></p>

Detailed player guides (in Japanese): [reading screens](https://miyabisun.github.io/bluearchive-aoi/guide/reading.html), [the 育成 tab](https://miyabisun.github.io/bluearchive-aoi/guide/plan.html), [the お仕事 tab](https://miyabisun.github.io/bluearchive-aoi/guide/work.html), and [troubleshooting](https://miyabisun.github.io/bluearchive-aoi/guide/trouble.html).

## Phones and Mac

If you play on a phone or tablet, switch the capture source under `≡` → `配信方法` in Aoi:

| Platform | Requirements | Guide (Japanese) |
| --- | --- | --- |
| Android | Android 11+ device and Windows 11 PC or Mac over USB or same Wi-Fi (no phone app or `adb` install needed) | [Android guide](https://miyabisun.github.io/bluearchive-aoi/guide/android.html) |
| iPhone | iPhone with a free RTMP streaming app (Moblin) on the same Wi-Fi as your Windows 11 PC or Mac | [Streaming guide](https://miyabisun.github.io/bluearchive-aoi/guide/stream.html) |
| macOS | [`bluearchive-aoi-universal-apple-darwin.dmg`](https://github.com/miyabisun/bluearchive-aoi/releases/latest/download/bluearchive-aoi-universal-apple-darwin.dmg) (allow first launch in System Settings → Privacy & Security; phone capture only) | [macOS guide](https://miyabisun.github.io/bluearchive-aoi/guide/mac.html) |

Running on macOS hardware, Android wireless debugging, and streaming from an iPhone have not yet been tested on physical devices.

## Safety and data privacy

- Aoi never clicks, sends keystrokes, or touches game memory or network traffic. The Windows overlay is rendered in a separate click-through transparent window.
- All read data stays local (`Documents\Aoi\aoi.yaml` and `%APPDATA%\io.github.miyabisun.bluearchive-aoi` or `~/Library/Application Support/io.github.miyabisun.bluearchive-aoi`).
- Network access is limited to GitHub release checks when you click `アップデートを確認`, plus local USB / LAN traffic when capturing a phone screen.

## Technical documentation

Architecture, recognition & solver specifications, `aoi.yaml` schema, local HTTP MCP tools (`http://127.0.0.1:4731/mcp`), and build/release instructions are documented (in Japanese) under [docs/dev/](docs/dev/README.md):

- [Screen reading, solver & overlay specification](docs/dev/specification.md)
- [Stored data, YAML schema & MCP server](docs/dev/data-and-mcp.md)
- [Development & maintenance](docs/dev/development.md)
- [UI design rules (DESIGN.md)](DESIGN.md)

## License

MIT ([LICENSE](LICENSE)). The bundled scrcpy server is licensed under Apache License 2.0 ([vendor/scrcpy](vendor/scrcpy)). Game icons and imagery belong to NEXON Games and Yostar; glyph banks use Noto Sans JP under the SIL Open Font License.
