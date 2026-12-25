# Swath for Firefox: sources and how to build

The add-on hands downloads to Swath, a download manager for Windows on the same PC. It is plain JavaScript: nothing is bundled, minified or fetched, and there are no packages to install.

```
node build.mjs
```

Needs Node.js 22.2 or newer on any system, nothing else. The result is the folder `firefox`, with the same contents as the uploaded file:

| File in the add-on | Comes from |
|---|---|
| `manifest.json` | `src/manifest.firefox.json`, unchanged |
| `background.js`, `alt.js`, `video.js` | `src/`, unchanged |
| `icons/*.png` | drawn by `build.mjs` |

The pictures are the same everywhere; another version of Node.js may compress them differently. The uploaded ones were made with Node.js 26.4.0 on Windows 11.

The script also makes the folder `chromium`, the same code with the manifest for Chrome and Edge. It is not part of this add-on.
