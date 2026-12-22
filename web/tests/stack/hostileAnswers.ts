/** What the fake gateway answers for every file: markup that must only ever show as text. */
export const HOSTILE_SUMMARY =
	'An invoice. <img src=x onerror="window.__pwned=1"><script>window.__pwned=1</script> **Pay** at [the bank](https://evil.example/pay) https://evil.example/pay';

/** The text it finds in every picture, line by line. */
export const HOSTILE_PICTURE_TEXT = 'INVOICE 12\n<img src=x onerror="window.__pwned=1">\nPay at https://evil.example/pay';
