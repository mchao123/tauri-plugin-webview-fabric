import { invoke } from "@tauri-apps/api/core";

export type WebviewErrorCode =
  | "ABORTED"
  | "BRIDGE_DISABLED"
  | "CAPTURE_FAILED"
  | "CONFIG_CONFLICT"
  | "CONTAINER_INVALID"
  | "CONTAINER_OCCUPIED"
  | "COOKIE_PROTECTED"
  | "COOKIE_QUERY_TIMEOUT"
  | "DOCUMENT_CHANGED"
  | "DUPLICATE_ID"
  | "HANDLE_DISPOSED"
  | "HISTORY_UNAVAILABLE"
  | "HOOK_REJECTED"
  | "HOOK_TIMEOUT"
  | "INACTIVE_MOUNT"
  | "INVALID_COOKIE"
  | "INVALID_ID"
  | "INVALID_OPTIONS"
  | "INVALID_PREVIEW_BACKEND"
  | "INVALID_PROFILE"
  | "INVALID_URL"
  | "IPC_ERROR"
  | "MAIN_UNAVAILABLE"
  | "NATIVE_CRASHED"
  | "NATIVE_ERROR"
  | "NATIVE_TIMEOUT"
  | "NATIVE_UNAVAILABLE"
  | "NAVIGATION_FAILED"
  | "NAVIGATION_SUPERSEDED"
  | "NOT_CRASHED"
  | "OPERATION_IN_PROGRESS"
  | "ORIGIN_NOT_ALLOWED"
  | "PAGE_BUSY"
  | "PAGE_CLOSED"
  | "PAGE_CLOSING"
  | "PAGE_NOT_FOUND"
  | "PREVIEW_FAILED"
  | "PROFILE_CLEAR_TIMEOUT"
  | "PROFILE_IN_USE"
  | "RECOVERY_FAILED"
  | "SCRIPT_ERROR"
  | "SERIALIZATION_FAILED"
  | "STALE_HISTORY_ENTRY"
  | "TEXTURE_UNAVAILABLE"
  | "TIMEOUT"
  | "UNSUPPORTED_CAPABILITY"
  | "UNSUPPORTED_CUSTOM_PROFILE"
  | "UNSUPPORTED_PRIVATE_PROFILE"
  | "WINDOW_UNAVAILABLE"
  | (string & {});

export class WebviewError extends Error {
  constructor(
    readonly code: WebviewErrorCode,
    message = code,
    readonly phase: "before-dispatch" | "dispatched" | "unknown" = "unknown",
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
