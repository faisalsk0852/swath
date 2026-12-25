# First start of Swath on the Mac

Swath needs macOS 13 or later. It runs on Macs with Apple silicon and with Intel.

There are two ways to install it. The first one is shorter.

## Install with one line

1. Open Terminal: press ⌘ and the space bar, type `Terminal`, press Return.
2. Paste this line and press Return:

   ```
   curl -fsSL https://raw.githubusercontent.com/faisalsk0852/swath/main/tools/mac/install.sh | sh
   ```

3. Swath opens. It is in Applications now, and you can close Terminal.

The line loads the newest version, checks it and puts it into Applications. It never asks for your password. [install.sh](../tools/mac/install.sh) is all that it runs.

## Or drag it into Applications

1. Load `Swath-<version>.dmg` from the [latest release](https://github.com/faisalsk0852/swath/releases/latest) and open it.
2. Drag Swath onto Applications, close the window, and open Swath from Applications. Do not start it inside the window with the arrow: macOS would run it from a hidden place that changes, where browsers do not find it and updates do not work.
3. macOS stops it the first time: "Swath" Not Opened. Press "Done", not "Move to Trash".
4. Open System Settings > Privacy & Security, scroll down to Security, press "Open Anyway" and confirm with your password. The button is there for about an hour after step 3.

Instead of steps 3 and 4 you can paste this line into Terminal, once:

```
xattr -dr com.apple.quarantine /Applications/Swath.app
```

## Why macOS stops it

- macOS says that Apple could not verify that Swath is free of malware. It says so about every app whose maker does not pay Apple for a certificate each year. Swath is free and has none. It does not mean that something was found.
- Browsers put a mark on what they load, and macOS checks apps with this mark. Terminal puts no mark on files, so macOS does not ask after the first way.
- Only do this for apps from a place you trust. The code of Swath is public at [github.com/faisalsk0852/swath](https://github.com/faisalsk0852/swath).

macOS may also ask whether Swath may use your Downloads folder. Press "Allow", or nothing can be saved there. It asks about your local network only when you load something from a device at home. After an update it may ask again, because without a certificate each version is a new app to macOS.

## Connect your browser

Press "Connect your browser" (or Settings > Browsers > Connect).

Swath shows the browsers that are in Applications. It knows Chrome, Edge, Firefox, Brave, Vivaldi, Opera, Opera GX, Chromium, Zen, Waterfox, LibreWolf and Floorp. With Vivaldi and Chromium macOS may not let Swath in; the row of that browser then says so.

### Chrome, Edge, Brave, Vivaldi, Opera and Chromium

1. The browser opens. Press ⌘V, then Return. The address is copied already.
2. Turn on "Developer mode". It is at the top right. Edge: bottom left, or in the menu of the page.
3. Drag "Swath for Chrome" (or the name of your browser) from the small window onto the page and let go at "Drop to install". Opera: let go in the middle of the page.
4. The small window shows a check mark. Leave Developer mode on. If Edge asks later whether to turn it off, choose "Not now".

### Firefox, Zen, Waterfox, LibreWolf and Floorp

1. The browser opens and asks whether to add Swath. Press "Add".
2. That is all. The browser keeps it.

Safari does not work with Swath.

## Try this

1. Click a download in the browser. A question appears in the middle of the screen. "Save" goes on, "Cancel" deletes.
2. Press Pause, then Resume.
3. When it is finished: Copy, then paste into a chat.
4. Copy a link, open Swath: the link is asked about by itself.
5. Move the mouse over a video on a website: "Download video". Not on YouTube and not for protected videos.
6. Set a limit in the speed box at the bottom left.
7. Close the window: Swath stays in the menu bar at the top of the screen, and downloads carry on.
8. Settings > About: "Check for updates", and forms for problems and ideas.

A new version: Settings > About > "Update now", or the line from the top once more.

Something feels wrong, however small? Settings > About > Report a problem.
