# Building a web app the operator can open from tunel

Follow this exactly. The operator opens your app from the tunel phone app, inside a frame, on its own address.

## The folder

An app is a folder. Put a `tunel-app.toml` in it. Choose exactly one of two tables: `[static]` or `[serve]`. Both, or neither, is refused.

A static app:

```toml
name = "yearly"                 # shown in the back bar

[static]                        # tunel serves the folder itself
entry = "index.html"            # relative to the folder
```

A served app:

```toml
name = "yearly"                 # shown in the back bar

[serve]                         # tunel runs this, and it serves
command = ["npx", "next", "start", "-H", "127.0.0.1"]
writes = ["private/"]           # the only paths it may write, relative
```

- `[static]`: plain files, no process. `entry` is the first page. Choose this when the app needs no server code.
- `[serve]`: tunel runs `command` (a non-empty list: program, then arguments) with the folder as its working directory. `writes` lists the relative folders it may write. A path in `writes` must stay inside the folder: no `..`, no absolute path, no symlink leading outside.
- A single `.html` file needs no manifest. It opens as a static app rooted at its folder.

## Static apps

- Keep state in the browser's `localStorage`. The folder cannot be written by a static app. Saved state can be lost when tunel reclaims an address for a page folder (a bare `.html` file with no manifest, once many pages compete for addresses). Apps with a `tunel-app.toml` keep theirs.
- Use relative links so the files load from any address.

## Serve apps

- Listen on `127.0.0.1:$PORT` only. Read the port from the `PORT` environment variable. Never hard-code a port. Never listen on `0.0.0.0` or any other address: tunel stops an app that listens beyond loopback.
- Many commands hard-code their own port (for example `npm run start` with `-p 41289`). Such a command never answers on `$PORT`. Call the program directly and pass the port, or make the script read `$PORT`.
- The command's arguments are not expanded: `$PORT` in `command` reaches the program as those five characters. Read `PORT` from the environment. A program that only takes the port as an argument is run as `["sh", "-c", "exec python3 -m http.server --bind 127.0.0.1 \"$PORT\""]`.
- The environment holds `PORT` (the loopback port) and `TUNEL_APP_ORIGIN` (the address the operator's phone uses, for example `https://host:8612`).
- Accept requests whose `Host` is the host of `$TUNEL_APP_ORIGIN` and whose `Origin` is `$TUNEL_APP_ORIGIN`. That origin starts with `https:` even though your app speaks plain HTTP: tunel does the encryption in front of it. Do not redirect to `http:` and do not reject the `https:` origin. Frameworks with an allowed-origins or allowed-hosts setting (Next.js, Vite, Django, Rails) need this set from `$TUNEL_APP_ORIGIN`.
- Serve the first page directly at `/` with a 2xx status. If you must redirect, stay on `$TUNEL_APP_ORIGIN` (never another origin, never `http:`), use at most 3 redirects, and make the final page answer 2xx. A 404 or 500 at `/`, or a longer or off-origin redirect, fails the open.
- The first page must allow framing by tunel. Send no `X-Frame-Options` header. If you send `Content-Security-Policy: frame-ancestors`, list tunel's origin, which is `$TUNEL_APP_ORIGIN` with port 8443 in place of the app's port. Never use `frame-ancestors 'none'` or `'self'`.
- Save every change when it happens, or on `SIGTERM` within 10 seconds. Leaving the app stops it, and after 10 seconds it is killed.
- Write only inside the folders listed in `writes`. The home directory is read-only. Put the data your app keeps under one of those folders.
- Install dependencies and run any build before you finish. Start-up has 20 seconds to answer.

## When you finish

Reply with the folder's path in a code span, relative to your working directory, for example `` `yearly/` `` or `` `apps/yearly` ``, so the operator can tap it. A folder directly in the working directory needs its trailing `/` to be tappable, as `yearly/` has; a nested one like `apps/yearly` already is. An absolute path works only if it is inside your working directory; a path outside it is not a link. Say it is an app.

## When the open is refused

The operator sees one of these sentences. Fix the cause and tell them to open it again. Nothing needs registering.

- "This folder is not an app." It has no `tunel-app.toml`. Add `tunel-app.toml` to the folder that you named.
- "The app’s settings file has a mistake." `tunel-app.toml` could not be read. The parser's message, shown underneath, names the field. Fix it. Common causes: both `[static]` and `[serve]`, neither, an empty `command`, or a `writes` path with `..`, an absolute path, or a symlink outside the folder.
- "The app’s command could not be started." The program in `command` is missing or not executable. Use a program that exists, with its full path if needed.
- "Safety limits could not be set up. No app was started." Tunel could not configure its shared resident/App slice or finish stopping legacy units. Tell the operator; changing the App's command will not resolve this.
- "The disk is almost full. No app was started. Free space, then try again." A writable filesystem is at Tunel’s emergency reserve, and Tunel is stopping resident and App work globally. Inspect available space; this does not identify which process caused the pressure.
- "The disk could not be checked. No app was started. Try again." Tunel could not read the disk safety status and has no current usable admission decision. Retry after its disk observer can publish one.
- "Stopped while starting." The process exited before it answered. Run the same command by hand with `PORT` set and read its error.
- "The app started but did not answer in time." It did not listen on `127.0.0.1:$PORT` within 20 seconds. The usual cause is a hard-coded port, or a slow build that belongs before you finish.
- "Its first page did not load." The app answered, but `/` did not give a 2xx. Fix the route, or the `entry` file of a static app.
- "The app was reachable from your network, so it was stopped." It must listen on `127.0.0.1` only. Bind to `127.0.0.1`, not `0.0.0.0` or `localhost` that resolves elsewhere.
- "This app can’t be shown here." The app refuses to be framed. Remove `X-Frame-Options`, and make `frame-ancestors` list tunel's origin.
- "The app’s address is in use by something else." Another program holds the port. Stop it and open again.
- "Too many apps have been opened, and no address is free." Each app folder keeps its address for good, and the range holds a fixed number of folders; closing an app frees none. Nothing in your folder fixes this. Tell the operator that freeing an address means removing a folder's entry from `apps.json` in tunel-cp's store directory, at the desk.
