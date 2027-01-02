# App Center's pictures

App Center shows what an app, a developer tool or a server component looks like
before it is installed: a picture on its card, and all of its pictures on its
page, where a click shows them over the whole window.

## Where they are

* `frontend/src/apps/packages/previews/<name>.webp`: 1440 × 900, for the page
  and the large view.
* `frontend/src/apps/packages/previews/<name>-s.webp`: 560 × 350, for cards and
  the row of small pictures.
* `frontend/src/apps/packages/previews.ts`: which pictures belong to what, and
  the line under each. The key is a package's id (`python`, `rast-db`), the id
  of an app that comes with RAST (`files`), or `component:<id>` for a server
  component. One picture may serve several of them.

They are part of RAST's frontend: App Center asks no other server for them, and
a browser loads each one only when its card or page shows. A package from
GitHub, or one that is newer than this RAST, has its icon in their place.

`npm test` checks that every picture named is there in both sizes, that no file
is left over, and that everything RAST itself lists has one.

## Taking one

* The real window, in RAST's dark theme, at 1200 × 750 and a device scale of
  1.5, cut at the window's edge. Developer tools show a file in Notepad beside
  Terminal, with the tool's own output.
* Sample content only: made-up names and companies, `example.com` addresses.
  Never a real server, account, customer, license or key.
* Something a person would do with it, so that the picture explains the app.
* A line of up to 80 letters that says what it shows, without a full stop.

With Pillow, both sizes from a screenshot:

```python
from PIL import Image

shot = Image.open("shot.png").convert("RGB")
for suffix, size, quality in (("", (1440, 900), 80), ("-s", (560, 350), 76)):
    shot.resize(size, Image.LANCZOS).save(f"name{suffix}.webp", quality=quality, method=6)
```
