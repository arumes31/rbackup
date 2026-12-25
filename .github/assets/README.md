# rbackup README art

Everything the README shows is self-hosted and can be rebuilt from this repository.

| File | Source | Rebuild |
|---|---|---|
| `banner-*.svg`, `features-*.svg`, `how-it-works-*.svg` | the `-dark.svg` file, edited by hand | `python3 .github/assets/build-light-svgs.py` writes the `-light.svg` files |
| `demo-tour.webp`, `demo-tour-still.webp` | four images of `assets/screenshots/` | `python3 .github/assets/build-screenshot-tour.py` (needs Pillow and DejaVu Sans) |
| `assets/screenshots/*.png` | a demo environment with made-up hosts and data | `docker build -t rbackup:test . && sh scripts/screenshots.sh` |
| `.github/social-preview.png` | `banner-dark.svg`, centred on a 1280 × 640 canvas | export by hand, then upload it in the repository settings |

## Rules for the SVGs

- Edit only the `-dark.svg` file. A new colour also needs a light partner in `build-light-svgs.py`.
- Animate only `opacity`, `transform` and `stroke-dashoffset`. Ambient loops take 4 to 12 seconds; the banner intro plays once.
- Keep the `prefers-reduced-motion` rule, and keep the picture complete without animations.
- Use system fonts only, and leave space at the end of each line: fonts differ in width.
- Repeat every claim in the `alt` text of the README, and make only claims that the code supports.

Optimize after an edit, then rebuild the light files:

```sh
docker run --rm -v "$PWD:/src" -w /src node:26-alpine \
  npx -y svgo@4.1.0 --config .github/assets/svgo.config.mjs -f .github/assets
python3 .github/assets/build-light-svgs.py
```

`svgo.config.mjs` keeps the ids, `<style>`, `<title>` and `<desc>`.

The screenshot tour uses the demo images, not a live recording. Set `RBACKUP_TOUR_FONT_DIR`
if the DejaVu fonts are not in `/usr/share/fonts/truetype/dejavu`.
