# Truce brand

- **Name:** Truce. Write it with a capital T, except for the `truce` command.
- **Tagline:** Your AIs agree before your code collides.

## Colours

| Name | Hex | Use |
|---|---|---|
| Ink | `#14182B` | Text, dark backgrounds, the one-colour logo |
| Teal | `#12A594` | Left half of the logo, "agreed" |
| Coral | `#FF6B4A` | Right half of the logo, highlights |
| Paper | `#FAF7F2` | Light backgrounds, text on Ink |

Teal and Coral are for shapes and large text. For body text use Ink on Paper, or Paper on Ink.

The desktop app also uses darker and lighter mixes of Ink, and one colour per member. They are in
`crates/truce-app/src/ui.rs`.

## Font

[Space Grotesk](https://fonts.google.com/specimen/Space+Grotesk), an open font: Bold for the name,
Regular for everything else. Use the system's sans-serif font where it isn't available.

## Logo

Two bold bracket shapes of the same size that meet and lock together: two sides, one agreement.

- Keep it flat: no gradients, shadows or outlines.
- Leave free space around it, at least a quarter of its width.
- Don't rotate it, stretch it or swap its colours.
- Use the one-colour version, in Ink or Paper, where the two colours don't stand out.

The two halves may slide together, as they do on the app's first screen. They always end up locked.

## Files

| File | Size | Use |
|---|---|---|
| `logo.png` | 1024×1024 | The logo on a transparent background |
| `logo-mono.png` | 1024×1024 | The logo in Ink only |
| `logo-left.png`, `logo-right.png` | 512×512 | The two halves, to animate them |
| `favicon.png` | 512×512 | Icons, down to 16 px |
| `banner.png` | 1280×640 | README header and GitHub social preview |
| `hero.png` | 1672×941 | Several laptops with different AI tools, connected to one Truce room |
| `app.png` | 1550×1000 | Screenshot of the desktop app for the README |
