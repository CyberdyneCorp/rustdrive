/**
 * A model gateway for the stack suite, started by serve-rustdrive.sh with
 * `node web/tests/stack/fake-gateway.ts 127.0.0.1:8092` (Node strips the types). It answers
 * `POST /v1/chat/completions` in the OpenAI format as a model fooled by a hostile file would: a
 * summary full of markup, and every offered label whose name is in the content. It keeps and
 * prints nothing of what it receives.
 */
import { createServer, type IncomingMessage } from 'node:http';
import { HOSTILE_SUMMARY } from './hostileSummary.ts';

interface ChatRequest {
	messages: Array<{ role: string; content: unknown }>;
}

/** The labels offered in the instructions: the JSON list after their last "The labels: ". */
function offeredLabels(instructions: string): string[] {
	return JSON.parse(instructions.split('The labels: ').at(-1)!) as string[];
}

function answer({ messages }: ChatRequest): string {
	const instructions = messages.find((message) => message.role === 'system')?.content;
	// Without instructions of its own the request asks for the text in a picture.
	if (typeof instructions !== 'string') return '[[NO TEXT]]';
	const content = JSON.stringify(messages.at(-1)!.content);
	const labels = offeredLabels(instructions).filter((name) => content.includes(name));
	return JSON.stringify({ summary: HOSTILE_SUMMARY, labels: labels.slice(0, 5), language: 'en' });
}

async function read(request: IncomingMessage): Promise<string> {
	const chunks: Buffer[] = [];
	for await (const chunk of request) chunks.push(chunk as Buffer);
	return Buffer.concat(chunks).toString();
}

const [host, port] = process.argv[2]!.split(':');
createServer((request, response) => {
	if (request.method !== 'POST') return void response.end('fake model gateway\n');
	read(request)
		.then((body) => {
			const completion = {
				choices: [{ index: 0, message: { role: 'assistant', content: answer(JSON.parse(body) as ChatRequest) }, finish_reason: 'stop' }],
				usage: { prompt_tokens: 100, completion_tokens: 20 }
			};
			response.setHeader('content-type', 'application/json').end(JSON.stringify(completion));
		})
		.catch(() => {
			console.error('a request could not be answered');
			response.writeHead(500).end();
		});
}).listen(Number(port), host, () => console.log(`fake model gateway on ${host}:${port}`));
