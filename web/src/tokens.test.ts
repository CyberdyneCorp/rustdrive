import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/** The design tokens of app.css (visual-refresh V1): both themes, every color, AA contrast. */
const css = readFileSync(new URL("./app.css", import.meta.url), "utf8");

const DARK_QUERY = "@media (prefers-color-scheme: dark)";

/** The custom properties declared in the first `:root { ... }` block of `source`. */
function rootTokens(source: string): Map<string, string> {
    const block = /:root\s*\{([^}]*)\}/.exec(source)?.[1] ?? "";
    const tokens = new Map<string, string>();
    for (const match of block.matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g))
        tokens.set(match[1]!, match[2]!.trim());
    return tokens;
}

const light = rootTokens(css);
const dark = rootTokens(css.slice(css.indexOf(DARK_QUERY)));
const colorNames = (tokens: Map<string, string>) =>
    [...tokens.keys()].filter((name) => name.startsWith("--color-")).sort();

function channel(hex: string, offset: number): number {
    const value = parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
    expect(hex, "contrast-checked tokens are #rrggbb").toMatch(
        /^#[0-9a-f]{6}$/i,
    );
    return (
        0.2126 * channel(hex, 1) +
        0.7152 * channel(hex, 3) +
        0.0722 * channel(hex, 5)
    );
}

/** `color-mix(in srgb, a share%, b)` of two #rrggbb colors, as #rrggbb. */
function mix(a: string, b: string, share: number): string {
    const at = (hex: string, offset: number) =>
        parseInt(hex.slice(offset, offset + 2), 16);
    const channels = [1, 3, 5].map((offset) =>
        Math.round(at(a, offset) * share + at(b, offset) * (1 - share)),
    );
    return `#${channels.map((value) => value.toString(16).padStart(2, "0")).join("")}`;
}

/** The WCAG 2 contrast ratio of two #rrggbb colors. */
function contrast(a: string, b: string): number {
    const [x, y] = [luminance(a), luminance(b)];
    return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

const REQUIRED = [
    "--color-bg",
    "--color-surface",
    "--color-surface-raised",
    "--color-border",
    "--color-text",
    "--color-text-muted",
    "--color-accent",
    "--color-accent-contrast",
    "--color-danger",
    "--color-success",
    "--color-warning",
];
const SCALES = [
    "--space-1",
    "--space-8",
    "--radius-sm",
    "--radius-md",
    "--radius-lg",
    "--shadow-sm",
    "--shadow-md",
];
const TYPE = [
    "--font-sans",
    "--font-mono",
    "--text-xs",
    "--text-sm",
    "--text-md",
    "--text-lg",
    "--text-xl",
];
const FOREGROUNDS = [
    "--color-text",
    "--color-text-muted",
    "--color-accent",
    "--color-danger",
    "--color-success",
    "--color-warning",
];
const BACKGROUNDS = ["--color-bg", "--color-surface", "--color-surface-raised"];

describe("design tokens", () => {
    it("declares the token set of V1", () => {
        for (const name of [...REQUIRED, ...SCALES, ...TYPE])
            expect(light.has(name), name).toBe(true);
    });

    it("overrides every color token in the dark theme, and only color and shadow tokens", () => {
        expect(colorNames(dark)).toEqual(colorNames(light));
        for (const name of dark.keys())
            expect(name).toMatch(/^--(color|shadow)-/);
    });

    it("styles disabled buttons with muted tokens, not opacity", () => {
        // Regression: `opacity: 0.5` washed out a disabled primary button (the empty Comment form).
        const rules = [
            ...css.matchAll(/([^{}]*:disabled[^{}]*)\{([^}]*)\}/g),
        ].map(([, selector = "", body = ""]) => ({
            selector: selector.trim(),
            body,
        }));
        const disabled = rules.filter(
            ({ selector }) => !selector.includes(":not(:disabled)"),
        );
        expect(disabled.length).toBeGreaterThan(0);
        for (const { selector, body } of disabled) {
            expect(body, selector).not.toMatch(/opacity/);
            expect(body, selector).toMatch(/var\(--color-text-muted\)/);
        }
    });

    it("uses no web font", () => {
        expect(css).not.toMatch(/@font-face|@import|url\(/);
    });

    for (const [theme, tokens] of [
        ["light", light],
        ["dark", dark],
    ] as const) {
        it(`meets AA contrast (4.5:1) for text and accent on the ${theme} theme`, () => {
            for (const fg of FOREGROUNDS) {
                for (const bg of BACKGROUNDS) {
                    const ratio = contrast(tokens.get(fg)!, tokens.get(bg)!);
                    expect(
                        ratio,
                        `${fg} on ${bg}: ${ratio.toFixed(2)}`,
                    ).toBeGreaterThanOrEqual(4.5);
                }
            }
            const onAccent = contrast(
                tokens.get("--color-accent-contrast")!,
                tokens.get("--color-accent")!,
            );
            expect(
                onAccent,
                "accent-contrast on accent",
            ).toBeGreaterThanOrEqual(4.5);
        });

        it(`keeps disabled button text readable (4.5:1) on the ${theme} theme`, () => {
            const ratio = contrast(
                tokens.get("--color-text-muted")!,
                tokens.get("--color-surface-muted")!,
            );
            expect(
                ratio,
                `text-muted on surface-muted: ${ratio.toFixed(2)}`,
            ).toBeGreaterThanOrEqual(4.5);
        });
    }

    it("computes contrast as WCAG does", () => {
        expect(contrast("#000000", "#ffffff")).toBeCloseTo(21, 5);
        expect(contrast("#777777", "#ffffff")).toBeCloseTo(4.48, 2);
    });

    it("mixes colors as color-mix in srgb does", () => {
        expect(mix("#ffffff", "#000000", 0.5)).toBe("#808080");
        expect(mix("#ff0000", "#0000ff", 0.25)).toBe("#4000bf");
    });
});

/** The tint LabelChips.svelte puts behind a chip's name: 14% of the label color over the surface. */
const CHIP_TINT = 0.14;
const chips = readFileSync(
    new URL("./lib/views/labels/LabelChips.svelte", import.meta.url),
    "utf8",
);

describe("label chips", () => {
    it("draw the name in the text color and tint only the background with the label color", () => {
        const chipRule = /\.chip \{([^}]*)\}/.exec(chips)?.[1] ?? "";
        expect(chipRule).toMatch(/\bcolor: var\(--color-text\);/);
        expect(chipRule).toContain(
            `color-mix(in srgb, var(--label-color) ${Math.round(CHIP_TINT * 100)}%, var(--color-surface))`,
        );
    });

    for (const [theme, tokens] of [
        ["light", light],
        ["dark", dark],
    ] as const) {
        it(`stay AA readable for black, white, yellow and green labels on the ${theme} theme`, () => {
            for (const label of [
                "#000000",
                "#ffffff",
                "#ffff00",
                "#00ff00",
                "#0000ff",
            ]) {
                const tint = mix(
                    label,
                    tokens.get("--color-surface")!,
                    CHIP_TINT,
                );
                const ratio = contrast(tokens.get("--color-text")!, tint);
                expect(
                    ratio,
                    `text on a ${label} chip: ${ratio.toFixed(2)}`,
                ).toBeGreaterThanOrEqual(4.5);
            }
        });
    }
});

/** Every view and route source file: components take their colors from the tokens. */
function sources(dir: URL): string[] {
    return readdirSync(dir, { recursive: true, encoding: "utf8" })
        .filter(
            (file) => /\.(svelte|ts)$/.test(file) && !/\.test\.ts$/.test(file),
        )
        .map((file) => new URL(file, dir).pathname);
}

describe("components", () => {
    const files = [
        ...sources(new URL("./lib/views/", import.meta.url)),
        ...sources(new URL("./routes/", import.meta.url)),
    ];

    it("finds the component sources", () => {
        expect(files.some((file) => file.endsWith("/ui/Menu.svelte"))).toBe(
            true,
        );
    });

    it("use the tokens, not literal colors", () => {
        const literal =
            /#[0-9a-f]{3}(?:[0-9a-f]{3})?(?:[0-9a-f]{2})?\b|\b(?:rgba?|hsla?)\(/i;
        const offenders = files.filter((file) =>
            literal.test(readFileSync(file, "utf8")),
        );
        expect(offenders).toEqual([]);
    });
});
