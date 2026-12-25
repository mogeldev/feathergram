# User guide

## First start

1. Go to <https://my.telegram.org/apps> and log in with your phone number. The code arrives as a message in Telegram.
2. Fill in the short form. Any title and short name will do.
3. Copy `api_id` and `api_hash` into the app. It remembers them after your first login.
4. On your phone, open Telegram, go to **Settings > Devices > Link Desktop Device**, and scan the QR code. It renews itself about every 30 seconds.
5. If your account has a two-step password, type it when asked.

To use your phone number instead, choose **Use phone number instead** below the QR code.

The API key tells Telegram which app is connecting. Every app needs one, and the official apps have theirs built in. Keep `api_hash` private: it is tied to your account and can't be revoked.

## Install and uninstall (Windows)

Run `feathergram-setup.exe`. It installs for your Windows account only, needs no administrator, and adds Feathergram to the Start menu. If you used the app before, you stay logged in.

To update, run a newer installer. To remove the app, use **Settings > Apps > Installed apps**. It asks whether to delete your login as well. If you want to end the session at Telegram too, choose **Log out** in the app first.

If either says that Feathergram is running, right-click its icon next to the clock and choose **Quit**.

## Everyday use

| To do this | Do that |
|---|---|
| Find a chat | Type in the box at the top left (Ctrl+K); Esc shows all chats again |
| Find a new person | Type a name or @username there and press Enter |
| Search in a chat | Click the magnifier at the top right (Ctrl+F) |
| Send a message | Press Enter or click the arrow; Shift+Enter starts a new line |
| Send files | Click the paper clip (Windows only) or drag them into the window, add a caption if you like, press Enter |
| Reply, react, copy, edit or delete | Point at the message and click **⋯** next to it |
| Add to or take back a reaction | Click it below the message |
| Save a photo | Click **⋯**, then **Save to Downloads** |
| Save another file | Click its **Save** button |
| Log out or quit | Click the three lines at the bottom left |

Good to know:

- One tick means sent, two ticks mean read.
- Messages sent within the same minute share one time below the last of them.
- Deleting removes the message for everyone. The app asks first.
- You can only edit messages without formatting such as bold text, because editing would remove it.
- JPEG and PNG pictures up to 10 MB are sent as photos. Everything else is sent as a file.
- If a message can't be sent, its text and files return to the text box.
- Links only open web addresses. Hover over one to see where it leads.

## Tray and notifications (Windows)

Closing the window keeps the app running next to the clock. Click the icon to bring the window back, or right-click it to quit.

You get a notification for new messages while the window is not in front. Chats you muted in Telegram stay quiet. Clicking a notification opens the chat.

## Your data

Everything is in the `.tg-client` folder in your home folder.

| File | Content |
|---|---|
| `login` | The keys that keep you logged in |
| `api` | Your API key |
| `lock` | Empty, stops the app from running twice |

On Windows, `login` and `api` are encrypted for your Windows account. Someone who copies them can't use them on another PC, but programs running under your own account can still read them. On other systems they are not encrypted, only closed to other users.

Messages and photos are never written to disk, apart from files you save yourself. Those go to your Downloads folder and are marked as coming from the internet, so that Windows can warn you before running one.

To remove everything, choose **Log out** in the menu, quit the app and delete the folder.

## Problems

**"The app is already running"**: look for its icon next to the clock.

**`API_ID_INVALID`**: Telegram did not accept the API key. Copy both values again from <https://my.telegram.org/apps>.

**"The saved login can't be used"**: this happens if the files come from another PC or Windows account. Log in again. The old file is kept as `login.unreadable`.

**You lost the PC**: on your phone, go to **Settings > Devices** and end the session.
