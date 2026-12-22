/**
 * A model gateway for the stack suite, started by serve-rustdrive.sh with
 * `node web/tests/stack/fake-gateway.ts 127.0.0.1:8092` (Node strips the types). It answers
 * `POST /v1/chat/completions` in the OpenAI format as a model fooled by a hostile file would: a
 * summary full of markup, every offered label whose name is in the content, and more markup as the
 * text in every picture. It keeps and prints nothing of what it receives.
 *
 * `PUT /outage` makes it refuse every request with 503 and `Retry-After: 1`, until `DELETE /outage`.
 */
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { HOSTILE_PICTURE_TEXT, HOSTILE_SUMMARY } from './hostileAnswers.ts';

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
	if (typeof instructions !== 'string') return HOSTILE_PICTURE_TEXT;
	const content = JSON.stringify(messages.at(-1)!.content);
	const labels = offeredLabels(instructions).filter((name) => content.includes(name));
	return JSON.stringify({ summary: HOSTILE_SUMMARY, labels: labels.slice(0, 5), language: 'en' });
}

async function read(request: IncomingMessage): Promise<string> {
	const chunks: Buffer[] = [];
	for await (const chunk of request) chunks.push(chunk as Buffer);
	return Buffer.concat(chunks).toString();
}

async function complete(request: IncomingMessage, response: ServerResponse): Promise<void> {
	const content = answer(JSON.parse(await read(request)) as ChatRequest);
	const completion = {
		choices: [{ index: 0, message: { role: 'assistant', content }, finish_reason: 'stop' }],
		usage: { prompt_tokens: 100, completion_tokens: 20 }
	};
	response.setHeader('content-type', 'application/json').end(JSON.stringify(completion));
}

let outage = false;

const [host, port] = process.argv[2]!.split(':');
createServer((request, response) => {
	if (request.url === '/outage') {
		outage = request.method === 'PUT';
		return void response.writeHead(204).end();
	}
	if (request.method !== 'POST') return void response.end('fake model gateway\n');
	if (outage) return void response.writeHead(503, { 'retry-after': '1' }).end();
	complete(request, response).catch(() => {
		console.error('a request could not be answered');
		response.writeHead(500).end();
	});
}).listen(Number(port), host, () => console.log(`fake model gateway on ${host}:${port}`));
