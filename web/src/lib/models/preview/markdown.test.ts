import { describe, expect, it } from 'vitest';
import { renderMarkdown } from './markdown';

describe('renderMarkdown', () => {
	it('renders Markdown', () => {
		expect(renderMarkdown('# Title\n\nSome *text* and [a link](https://example.com).')).toBe(
			'<h1>Title</h1>\n<p>Some <em>text</em> and <a href="https://example.com">a link</a>.</p>\n'
		);
	});

	it('escapes raw HTML blocks and inline tags', () => {
		const html = renderMarkdown('<script>alert(1)</script>\n\nHi <img src=x onerror="alert(2)"> <b>bold</b>');

		expect(html).not.toMatch(/<script|<img|<b>/);
		expect(html).toContain('&lt;script&gt;alert(1)&lt;/script&gt;');
		expect(html).toContain('&lt;img src=x onerror=&quot;alert(2)&quot;&gt;');
	});

	it.each(['javascript:alert(1)', 'JAVASCRIPT:alert(1)', 'vbscript:msgbox(1)', 'data:text/html,<script>alert(1)</script>', 'file:///etc/passwd'])(
		'drops a %s link',
		(url) => {
			const html = renderMarkdown(`[click](${url}) ![img](${url})`);

			expect(html).not.toContain('href=');
			expect(html).not.toContain('src=');
		}
	);

	it('escapes attributes in link titles and code', () => {
		const html = renderMarkdown('[a](https://e.com "x\\" onmouseover=\\"alert(1)") `<i>`');

		expect(html).toContain('title="x&quot; onmouseover=&quot;alert(1)"');
		expect(html).toContain('<code>&lt;i&gt;</code>');
	});
});
