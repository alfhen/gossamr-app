import type { HarnessAction, HarnessServer, HarnessStatus } from "../types";

export const MOCK_HARNESS_BUILD = "2f6c1a9e04b7";
const OLDER_BUILD = "9d0e33c41a20";
export const MOCK_SERVER_BUILD = "5b81d07e3c92";
/** A host the mock can't reach, as when `harness serve` doesn't run there. */
export const MOCK_UNREACHABLE_HOST = "down-box";
export const MOCK_HARNESS_FAILURE = "The harness can't start: the path of its folder is too long for macOS (118 bytes, at most 103).";

/** The harness beside the app, as the desktop backend reports it: running the bundled build unless told otherwise. */
export class MockHarness {
  private status: HarnessStatus;
  private stoppedByYou = false;
  private listeners = new Set<() => void>();
  /** Every read fails until `reach`, as when the desktop backend can't answer. */
  private unreachable: boolean;
  /** Reads answer and every Start, Restart or Stop fails. */
  private refuses: boolean;

  /** "older" runs another build of the same protocol; "failed" can't start, and says why; "unreachable" fails until `reach`; "refuses" fails every action. */
  constructor(start?: "older" | "failed" | "unreachable" | "refuses") {
    this.unreachable = start === "unreachable";
    this.refuses = start === "refuses";
    this.status =
      start === "failed"
        ? { state: "failed", build: null, bundledBuild: MOCK_HARNESS_BUILD, update: false, message: MOCK_HARNESS_FAILURE }
        : { state: "running", build: start === "older" ? OLDER_BUILD : MOCK_HARNESS_BUILD, bundledBuild: MOCK_HARNESS_BUILD, update: start === "older", message: null };
  }

  /** The token the mock's server holds, once one was given. */
  private serverToken: string | null = null;

  act(action?: HarnessAction): HarnessStatus {
    if (this.unreachable || (action && this.refuses)) throw new Error("the backend didn't answer");
    if (this.status.server) return { ...this.status };
    if (action === "stop") {
      this.stoppedByYou = true;
      this.status = { ...this.status, state: "stopped", build: null, update: false, message: "Stopped." };
    } else if (action || (!this.stoppedByYou && this.status.state === "running")) {
      if (action) this.stoppedByYou = false;
      if (action || this.status.state !== "failed") {
        const message = action === "restart" ? "Restarted." : action ? null : this.status.message;
        this.status = { state: "running", build: action ? MOCK_HARNESS_BUILD : this.status.build, bundledBuild: MOCK_HARNESS_BUILD, update: action ? false : this.status.update, message };
      }
    }
    return { ...this.status };
  }

  /** As the desktop backend: a server is chosen only once its harness takes the token. */
  home(server: HarnessServer | null, token?: string): HarnessStatus {
    if (!server) {
      this.status = { state: "running", build: MOCK_HARNESS_BUILD, bundledBuild: MOCK_HARNESS_BUILD, update: false, message: null };
      return { ...this.status };
    }
    const given = token?.trim() || this.serverToken;
    if (!given) throw new Error("Give the token `harness token first` printed on the server.");
    if (!/^[0-9a-f]{64}$/i.test(given)) throw new Error("That isn't a harness token: it is the 64 hex digits `harness token first` prints.");
    if (server.host === MOCK_UNREACHABLE_HOST) throw new Error(`Gossamr couldn't reach the harness on ${server.host}. Check that \`harness serve\` runs there.`);
    this.serverToken = given;
    this.status = { state: "running", build: MOCK_SERVER_BUILD, bundledBuild: MOCK_HARNESS_BUILD, update: false, message: null, server: { ...server } };
    return { ...this.status };
  }

  reach() {
    this.unreachable = false;
  }

  onChanged(listener: () => void) {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  }
}
