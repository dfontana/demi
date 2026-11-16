import type { BridgeClient, NotificationHandler } from "../src/client.ts";
import type {
  CallParams, IsolatedCallParams, Method, MethodParams, MethodResult, Notification,
} from "../src/protocol.ts";

/** Each stub is checked against its actual method, never a caller-selected
 * return type. The one indexed lookup below restores the correlation that
 * TypeScript loses when indexing a mapped table with a generic method. */
type Handlers = { [M in Method]?: (params: MethodParams<M>) => MethodResult<M> | Promise<MethodResult<M>> };

export function fakeClient(handlers: Handlers): BridgeClient & { notify: NotificationHandler } {
  const listeners = new Set<NotificationHandler>();
  async function invoke<M extends Method>(name: M, params: MethodParams<M>): Promise<MethodResult<M>> {
    const handler = handlers[name] as ((params: MethodParams<M>) => MethodResult<M> | Promise<MethodResult<M>>) | undefined;
    if (!handler) throw new Error(`unexpected daemon method ${name}`);
    return handler(params);
  }
  return {
    start() {},
    stop() {},
    call<M extends Method>(name: M, ...[params]: CallParams<M>) {
      return invoke(name, (params ?? {}) as MethodParams<M>);
    },
    callIsolated<M extends Method>(name: M, ...[params, signal]: IsolatedCallParams<M>) {
      signal?.throwIfAborted();
      return invoke(name, (params ?? {}) as MethodParams<M>);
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
