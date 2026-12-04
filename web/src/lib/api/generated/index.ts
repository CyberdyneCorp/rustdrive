/**
 * The Rustdrive API contract as TypeScript types.
 *
 * `schema.d.ts` is generated from `openapi/rustdrive.json` by `npm run api:generate`, which
 * runs before every `npm run check`; never edit it by hand. CI regenerates it and fails when the
 * committed copy differs (`.github/workflows/openapi.yml`).
 *
 * The `overrides` block in `package.json` exists only because openapi-typescript 7.13.0 declares
 * a `typescript ^5.x` peer while the app is on TypeScript 6; it makes the generator use the app's
 * compiler. Drop it once openapi-typescript accepts TypeScript 6 as a peer.
 *
 * This file is hand-written: it names the generated types and ties them to the app's models, so
 * an API change that drops or retypes a field the app reads fails `npm run check`.
 */
import type { Problem as ProblemModel } from '$lib/models/problem';
import type { components, operations, paths } from './schema';

export type { components, operations, paths };

/** Every named schema of the API, e.g. `Schema<'File'>` or `Schema<'DriveList'>`. */
export type Schemas = components['schemas'];
export type Schema<Name extends keyof Schemas> = Schemas[Name];

/** The stable machine-readable error codes of problem+json answers. */
export type ErrorCode = Schema<'ErrorCode'>;

/** Compiles only when `T` is `true`. */
type Expect<T extends true> = T;

/** The problem+json members the error presenter reads (`$lib/models/problem`). */
type PresentedProblem = Required<Pick<ProblemModel, 'type' | 'title' | 'status' | 'code'>>;

/** Fails `npm run check` when the API's problem body stops carrying what the presenter needs. */
export type ProblemContract = Expect<Schema<'Problem'> extends PresentedProblem ? true : false>;
