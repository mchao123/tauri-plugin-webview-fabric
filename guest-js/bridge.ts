import { invoke } from "@tauri-apps/api/core";

export class WebviewError extends Error {
  constructor(
    readonly code: string,
    message = code,
  ) {
    super(message);
    this.name = "WebviewError";
  }
}

export async function call<T = void>(
  command: string,
  args: Record<string, unknown> = {},
): Promise<T> {
  try {
    return await invoke<T>("plugin:webview-fabric|" + command, args);
  } catch (reason) {
    const failure = reason as Partial<WebviewError> | undefined;
    throw new WebviewError(
      failure?.code ?? "IPC_ERROR",
      failure?.message ?? String(reason),
    );
  }
}
