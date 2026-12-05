import MarkdownIt from 'markdown-it';

declare const safeHtml: unique symbol;

/**
 * HTML produced by `renderMarkdown`. The type marks the only HTML the app ever renders as markup
 * (the Markdown preview); nothing else can be passed where it is expected.
 */
export type SafeMarkdownHtml = string & { readonly [safeHtml]: true };

/**
 * Raw HTML is off: `<script>`, `<img onerror>` and every other tag in the source come out as
 * escaped text. markdown-it's link validation drops `javascript:`, `vbscript:`, `file:` and
 * non-image `data:` URLs from links and images.
 */
const markdown = new MarkdownIt({ html: false, linkify: false, typographer: false });

/** Renders untrusted Markdown (file content, comment bodies) to HTML that carries no markup of its own. */
export function renderMarkdown(source: string): SafeMarkdownHtml {
	return markdown.render(source) as SafeMarkdownHtml;
}
