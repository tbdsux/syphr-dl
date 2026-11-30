# Browser extension

The Syphr extension (WXT, in the sibling `extension` repo) hands downloads from Chrome, Edge, Brave, Chromium, Vivaldi, Arc and Firefox to the app, the way IDM's extension does. The app side is `src/browser.rs`.

## What the extension does

- **Catches downloads.** When the browser starts a download whose file type is in the extension's list (the app's default list), the extension cancels it and sends the link to Syphr. Links without an extension, such as `/download?id=3`, are caught when the server marks them as a file to save rather than a page. Private windows, `blob:`/`data:` links and sites on the skip list stay in the browser. If Syphr can't be reached, the browser downloads the file again as usual.
- **Context menus** on links, videos and audio, selections (every link in the selection) and the page itself (for yt-dlp to find the media).
- **Video button.** A "Download with Syphr" button over any video at least 200×120 under the pointer, in every frame. A video with a plain file source sends that file; a stream (`blob:` source) sends the page, for yt-dlp.
- **Popup.** Connection status, the catch switch and a per-site switch, "Download video from this page", and a checklist of the files (or all links) on the page to send together.

By default Syphr shows its panel (one link) or the batch dialog (several) before downloading. Turning off **Ask before downloading** in the extension's settings adds them straight away.

## How it reaches the app

Browsers only let an extension talk to a local program through native messaging: the browser starts a registered program and exchanges JSON messages with it over stdin/stdout, each prefixed by its length as a native-endian `u32`. Syphr's own binary is that program.

```
extension ──native message──▶ syphr-dl (host mode) ──loopback + secret──▶ running Syphr
                                     └── not running: starts Syphr with the links on its command line
```

- **Host mode.** `main` checks the arguments before anything else. Chromium starts a host with the caller's origin (`chrome-extension://ID/`), Firefox with the manifest path and the extension's ID; either way the binary answers messages and exits when the browser closes the pipe, without opening a window.
- **Messages.** `{"action":"ping"}` answers `{"ok":true,"version":…,"running":…}`; `running` comes from forwarding an empty silent request, which the app ignores. `{"action":"add","urls":[…],"silent":bool}` forwards an `AddRequest` the way a second launch does (see [architecture.md](architecture.md#command-line-and-other-launches)), or starts Syphr detached with the links and `--silent` when it isn't running. Anything that isn't a web link is dropped, and the extension can never pick the folder or file name.
- **Registration.** At every launch the app writes the host manifest for each browser that has a profile folder, so a moved or updated app keeps working. macOS and Linux get a `dev.tbdsux.syphr.json` in each browser's `NativeMessagingHosts` folder (Firefox: `Mozilla/NativeMessagingHosts`, `~/.mozilla/native-messaging-hosts`); Windows keeps the manifests in Syphr's folder under `browser/` and points `HKCU\Software\<browser>\NativeMessagingHosts\dev.tbdsux.syphr` at them. A browser installed later is picked up at Syphr's next launch.
- **Who may call it.** The manifest allows only Syphr's extension: in Chromium the ID fixed by the `key` in the extension's manifest (`iednphmemehlafppolfkgmfjejchcmoj`), in Firefox `syphr@tbdsux.dev`. A Chrome Web Store listing gets its own ID; add it to `CHROME_ORIGINS` in `src/browser.rs` when there is one.

## Limits

- Syphr downloads without the browser's cookies, so a file behind a sign-in may fail in Syphr. Users can put such sites on the skip list.
- POST-only downloads and files the page builds in memory (`blob:`) stay in the browser.
