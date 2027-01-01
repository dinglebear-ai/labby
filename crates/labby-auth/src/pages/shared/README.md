# The pages before a shared file

`../shared_file.rs` puts these together for a public link (`/s/…`). They follow
the login screen of the GPUI app (`jmagar/labby-desktop`, `src/shell/login.rs`
and `tools/labby-theme.json`): the same colours, font, form and sunset ground.
The OAuth pages in `../aurora/` keep their own look.

- `page.css`: the whole look, dark and light, with CSS-only motion.
- `papers.svg`: the picture. It ends inside an open `<svg>` in the tile, where
  the icon of the page goes. It shows made-up papers, never the visitor's file.
- `fonts.css`: IBM Plex Sans 2.0.0, Regular and SemiBold, the unchanged
  `split/woff2/*-Latin1.woff2` files of `@ibm/plex-sans`, under the SIL Open
  Font License in `LICENSE-ibm-plex-sans.txt`.
- The icons in `shared_file.rs` are from Lucide (ISC), the marks of sign-in providers from
  Simple Icons (CC0).

The pages load nothing and run no scripts: their content security policy allows
inline styles and `data:` fonts only.
