# Embedded fonts

| File | Source | License |
|---|---|---|
| `Inter-Regular.ttf`, `Inter-SemiBold.ttf` | Inter 4.1 (github.com/rsms/inter, release zip, `extras/ttf`) | SIL OFL 1.1, `LICENSE-Inter.txt` |
| `JetBrainsMono-Regular.ttf` | JetBrains Mono 2.304 (github.com/JetBrains/JetBrainsMono, `fonts/ttf`) | SIL OFL 1.1, `LICENSE-JetBrainsMono.txt` |
| `lucide.ttf` | lucide-static 0.469.0 (`font/lucide.ttf`) | ISC, `LICENSE-Lucide.txt` |

All four are subset with fontTools.

Text fonts:

```
python -m fontTools.subset <font>.ttf --output-file=<font>.ttf --layout-features=kern,liga,calt,tnum,case \
  --unicodes="U+0020-007E,U+00A0-00FF,U+0100-017F,U+0400-045F,U+0490-0491,U+2010-2027,U+2030-203A,U+2190-2199,U+2212,U+2215,U+2248,U+2260-2265,U+00D7,U+0394,U+2116,U+20AC,U+2022,U+25B2-25BC,U+2026"
```

The icon font keeps only the codepoints listed in `src/theme.rs` (`mod icon`, plus a few
spare ones). To add an icon:
1. find its code in lucide-static `font/info.json`;
2. subset the original `lucide.ttf` again with that code added;
3. add the constant to `theme::icon`.

Subsetting is allowed by the OFL; the font names are unchanged.
