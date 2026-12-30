# Feathergram

[![Build Status](https://github.com/mogeldev/feathergram/actions/workflows/build.yml/badge.svg)](https://github.com/mogeldev/feathergram/actions/workflows/build.yml)

A small, fast Telegram client for the desktop, written in Rust. It is one 11 MB program with no installer, no browser engine and almost no CPU use when idle.

This is an unofficial app. It is not made or endorsed by Telegram.

## Compared with Telegram Desktop

Measured with version 0.2 on one Windows 11 PC against Telegram Desktop 7.5.4. Both were signed in and showing their start screen.

| | Feathergram | Telegram Desktop |
|---|---|---|
| Program size on disk | 9.7 MB | 279 MB |
| Window appears | 0.19–0.25 s | 0.83–0.86 s |
| Memory (Task Manager figure) | 40 MB | 216–243 MB |
| CPU time to start up | about 0.2 s | about 2.2 s |

Telegram Desktop does far more, and part of the difference pays for that. Opening chats with many photos raises memory use in both.

## What it does

- Log in by QR code or phone number, with two-step passwords
- Read and send messages, reply, forward, edit, delete and react
- Bold, italic, strikethrough and code
- See photos, stickers and previews of GIFs and videos, paste pictures, send and save files
- Play voice messages (Windows only)
- Vote in polls, use forum topics, see who is in a group
- Your chat folders and archive; mute, pin and archive chats
- Drafts shared with your other devices
- Find chats, people and messages
- Notifications that respect muted chats, a tray icon and start with Windows (Windows only)
- Keep the login encrypted on disk (Windows only)

Not included: calls, stories, secret chats, moving stickers and GIFs, custom emoji, video playback, recording voice messages, and creating groups, folders or polls.

## Get started

You need [Rust](https://rustup.rs) 1.95 or newer. On Windows you also need Microsoft's C++ Build Tools.

```
git clone https://github.com/mogeldev/feathergram
cd feathergram
cargo run --release
```

On Windows, clone into a folder with a short path. The linker fails on very long ones.

To build a Windows installer, which also sets up the uninstaller, install [Inno Setup 6](https://jrsoftware.org/isinfo.php) and run this after `cargo build --release`:

```
iscc installer\feathergram.iss
```

The first start asks for a Telegram API key. Create one for free at <https://my.telegram.org/apps>, paste it in, then scan the QR code with your phone. The [user guide](docs/guide.md) has the details.

Only Windows has been tested. The code has fallbacks for Linux and macOS, but nobody has built it there yet.

## More

- [User guide](docs/guide.md): every feature, where your data is, and fixes for common problems
- [How it works](docs/architecture.md): for changing the code
