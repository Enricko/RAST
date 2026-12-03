// An error with a code a caller reads (`window_closed`, `held`, `busy`, …):
// the desktop hands it on to the app package that asked (RAST host API 10).

export class CodedError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

export function codeOf(error: unknown): string | undefined {
  return error instanceof CodedError ? error.code : undefined;
}
