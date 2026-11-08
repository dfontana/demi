import type { BridgeClient, NotificationHandler } from "../src/client.ts";
import type {
  CallArgs, CallParams, IsolatedCallArgs, IsolatedCallParams,
  Method, MethodParams, MethodResult, Notification,
} from "../src/protocol.ts";

/** Each stub is checked against its actual method, never a caller-selected
 * return type. The one indexed lookup below restores the correlation that
 * TypeScript loses when indexing a mapped table with a generic method. */
type Handlers = { [M in Method]?: (params: MethodParams<M>) => MethodResult<M> | Promise<MethodResult<M>> };

export function fakeClient(handlers: Handlers): BridgeClient & { notify: NotificationHandler } {
  const listeners = new Set<NotificationHandler>();
  let shutdown = new AbortController();
  async function invoke<M extends Method>(name: M, params: MethodParams<M>): Promise<MethodResult<M>> {
    const handler = handlers[name] as ((params: MethodParams<M>) => MethodResult<M> | Promise<MethodResult<M>>) | undefined;
    if (!handler) throw new Error(`unexpected daemon method ${name}`);
    return handler(params);
  }
  return {
    start() { if (shutdown.signal.aborted) shutdown = new AbortController(); },
    stop() { shutdown.abort(new Error("Demi bridge connection stopped")); },
    get shutdownSignal() { return shutdown.signal; },
    call<M extends Method>(...args: CallArgs & [method: M, ...params: CallParams<NoInfer<M>>]) {
      return invoke(args[0], (args[1] ?? {}) as MethodParams<M>);
    },
    callIsolated<M extends Method>(...args: IsolatedCallArgs & [method: M, ...params: IsolatedCallParams<NoInfer<M>>]) {
      shutdown.signal.throwIfAborted();
      args[2]?.throwIfAborted();
      return invoke(args[0], (args[1] ?? {}) as MethodParams<M>);
    },
    onNotification(handler) {
      listeners.add(handler);
      return () => { listeners.delete(handler); };
    },
    async notify(push: Notification) {
      for (const handler of listeners) await handler(push);
    },
  };
}
