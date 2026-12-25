# How it works

The app has two threads. The window runs on the main thread with [egui](https://github.com/emilk/egui). Everything that talks to Telegram runs on a second thread with [grammers](https://codeberg.org/Lonami/grammers), so a slow network never freezes the window.

```
window  ── Cmd ──►  Telegram thread
window  ◄─ Event ─  Telegram thread
```

`Cmd` and `Event` in `backend.rs` list everything the two can say to each other. A new feature usually adds one of each.

## Files

| File | Job |
|---|---|
| `src/main.rs` | The app's state, and what each `Event` changes in it |
| `src/ui.rs` | Draws the window and turns clicks into `Cmd`s |
| `src/backend.rs` | Login, updates, sending, downloads |
| `src/vault.rs` | The saved login |
| `src/markup.rs` | Turns `**bold**` and the like into Telegram's formatting and back |
| `src/voice.rs` | Decodes voice messages |
| `src/platform.rs` | Windows encryption, notifications, tray, sound, start with Windows and file dialog, with stand-ins for other systems |
| `src/tests.rs` | Tests that drive the window with fake clicks and typing |

## Decisions worth knowing

- **Drawing happens only when something changes.** After sending an `Event`, the Telegram thread asks for a redraw. The test `idle_costs_nothing` guards this.
- **Text messages go through one queue per chat**, so they arrive in the order they were typed and a slow-mode group doesn't delay other chats. Messages with files are sent separately, so a big upload doesn't hold up the text.
- **Nothing typed gets lost.** A failed message returns to the text box, even if you have typed something else since. See `Thread::restore`.
- **Message pages are merged by id** (`merge` in `main.rs`). Reloading a chat drops older messages that would leave a gap.
- **Logging out** ends the async runtime and with it every running task, then starts over. All state of the account is in the `Account` struct, which is replaced as a whole.
- **Only the login keys are saved.** Peers and update state stay in memory and are loaded again at each start.
- **Content from other people is not trusted.** `safe_name` cleans file names, `web_url` only lets web addresses through, and saved files are marked as downloaded.

## Known limits

Search the code for `shortcut:` to find them:

- Every loaded message is laid out on each redraw. Very long scrollbacks may get slow.
- Photos stay in memory until you leave the chat, profile pictures until you log out.
- A forum shows its first 100 topics.
- Search in a forum topic looks at no more than 1000 matches from the whole forum.
- Voice messages play from the start, without pausing.

## Tests

```
cargo test
cargo clippy --all-targets
```

The tests need no account and no network. They don't cover the conversation with Telegram itself, so try changes to `backend.rs` with a real account. Saved Messages is a good place for that.
