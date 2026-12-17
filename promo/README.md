# xtervo promo page

Standalone product page for xtervo. No build step and no external requests: open
`index.html` directly, or serve the directory:

```bash
python3 -m http.server 8080 --directory promo
# http://localhost:8080/
```

Contents:

- `index.html` — page structure and copy
- `styles.css` — editorial layout, responsive rules, reduced-motion handling
- `app.js` — scroll reveals, nav state, install-command copy
- `assets/terminal.png` — real xtervo session (Yaru Dark, 1260×868)
- `assets/settings.png` — real Settings → Appearance page (1260×868)
- `en/index.html` — English version, served at `/en/` on Pages
- `assets/icon.png` — application icon
- `wallpapers/` — 4 wordmark wallpapers in 1080p/2K/4K (see `wallpapers/README.md`)

Both screenshots are actual captures of the app (private Xvfb, winit-software),
not mockups. If the UI changes, replace the files and keep the 1260×868 aspect
ratio used by the frames.
