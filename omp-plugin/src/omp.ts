// The parts of omp's extension API this plugin uses; omp ships no type package to import.

export interface Exec {
  stdout: string;
  stderr: string;
  code: number;
  killed: boolean;
}
export interface Ctx {
  cwd: string;
  hasUI: boolean;
  agent?: { kind: string };
  ui: {
    notify(message: string, level: "info" | "warning" | "error"): void;
    setStatus(key: string, text: string | undefined): void;
  };
  sessionManager: { getArtifactsDir(): string | undefined | null; getSessionId(): string };
  setInterval(callback: () => unknown, ms: number): unknown;
  setTimeout(callback: () => unknown, ms: number): unknown;
  clearTimer(timer: unknown): void;
  isIdle(): boolean;
  abort(): void;
  shutdown(): void | Promise<void>;
  /** In a tool that shadows a native one: runs the native tool. */
  invokeTool?(params: Record<string, unknown>, options?: { signal?: AbortSignal }): Promise<ToolResult>;
}
export interface ToolResult {
  content: Array<{ type: string; text?: string }>;
  details?: unknown;
}
/** A command handler's context has what changes the session too. */
export interface CommandCtx extends Ctx {
  waitForIdle(): Promise<void>;
  newSession(): Promise<unknown>;
}
export interface ToolResultEvent {
  toolName: string;
  input: Record<string, unknown>;
  content: Array<{ type: string; text?: string }>;
  isError: boolean;
}
export interface Events {
  session_start: (event: unknown, ctx: Ctx) => void;
  session_switch: (event: unknown, ctx: Ctx) => void;
  agent_start: (event: unknown, ctx: Ctx) => void;
  agent_end: (
    event: {
      messages: Array<{ role?: string; stopReason?: string; errorMessage?: string }>;
      isTerminal?: boolean;
    },
    ctx: Ctx,
  ) => void;
  session_shutdown: (event: unknown, ctx: Ctx) => void;
  session_stop: (
    event: { stop_hook_active?: boolean },
    ctx: Ctx,
  ) => { decision: "block"; reason: string } | undefined;
  before_agent_start: (
    event: { systemPrompt: string[] },
    ctx: Ctx,
  ) => Promise<{ systemPrompt: string[] } | undefined>;
  tool_result: (
    event: ToolResultEvent,
    ctx: Ctx,
  ) => Promise<{ additionalContext: string } | undefined>;
  tool_call: (
    event: { toolName: string; input: Record<string, unknown> },
    ctx: Ctx,
  ) => Promise<
    | { block: true; reason: string }
    | { input: Record<string, unknown>; additionalContext?: string }
    | undefined
  >;
  plan_review_requested: (
    event: { planFilePath: string; planContent: string; title: string },
    ctx: Ctx,
  ) => void;
  plan_review_resolved: (event: { choice?: string }, ctx: Ctx) => void;
  link_activate: (event: { url: string; scheme: string }, ctx: Ctx) => void | Promise<void>;
}
/** A schema of `pi.zod`, omp's Zod-compatible builder; each method returns a new one. */
export interface ZodType {
  describe(text: string): ZodType;
  optional(): ZodType;
  int(): ZodType;
  /** The least number, or for a string or array the least length. */
  min(n: number): ZodType;
  /** The largest number, or for a string or array the largest length. */
  max(n: number): ZodType;
  regex(pattern: RegExp, message?: string): ZodType;
}
export interface Zod {
  object(shape: Record<string, unknown>): unknown;
  string(): ZodType;
  array(item: unknown): ZodType;
  boolean(): ZodType;
  number(): ZodType;
  enum(values: readonly string[]): ZodType;
  record(key: unknown, value: unknown): ZodType;
}
export interface ToolDefinition {
  name: string;
  label: string;
  description: string;
  parameters: unknown;
  /** `exec` when left out: the user approves a call that changes something. */
  approval?: "read";
  /** `discoverable` when left out: omp offers the tool when it is asked for. */
  loadMode?: "essential";
  execute(
    id: string,
    params: Record<string, unknown>,
    signal: AbortSignal | undefined,
    onUpdate: unknown,
    ctx: Ctx,
  ): Promise<ToolResult>;
}
export interface Pi {
  on<E extends keyof Events>(event: E, handler: Events[E]): void;
  exec(
    command: string,
    args: string[],
    options: { cwd: string; signal: AbortSignal },
  ): Promise<Exec>;
  sendMessage(
    message: { customType: string; content: string; display: boolean },
    options: { deliverAs: "aside" | "nextTurn"; triggerTurn?: boolean },
  ): void;
  registerCommand(
    name: string,
    command: { description: string; handler: (args: string, ctx: CommandCtx) => Promise<void> },
  ): void;
  registerTool(tool: ToolDefinition): void;
  // Optional: `omp plugin install` runs the factory against a throwaway API without them.
  registerLinkScheme?(scheme: string): void;
  registerAssistantTextRenderer?(
    renderer: (c: { text: string; streaming: boolean }) => string | undefined,
  ): void;
  getAllTools(): Array<{ name?: unknown; description?: unknown }>;
  zod: Zod;
}
