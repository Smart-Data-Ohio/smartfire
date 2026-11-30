import { Context, Effect, Layer, type Scope, Stream } from "effect";
import * as Socket from "effect/socket/Socket";
import type { ServerFrameWire as ServerFrame } from "../api/schema/sync.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { decodeFrames, encodeClientFrame } from "./protocol.ts";
import { SyncSocketError } from "./socket-error.ts";

export { SyncSocketError } from "./socket-error.ts";

/** One open connection to `/api/v1/sync`. */
export interface SyncConnection {
  /** Frames from the server, decoded; fails when the connection drops. */
  readonly incoming: Stream.Stream<ServerFrame, SyncSocketError>;
  /** Sends one frame. A frame written to a dying connection is lost, never an error. */
  readonly send: (frame: ClientFrame) => Effect.Effect<void>;
  /**
   * Evaluates `produce` and writes the frame in one synchronous operation (no Effect yield
   * boundary between the guard and `ws.send`). `onSent` runs only after the write completes.
   */
  readonly sendIf?: (
    produce: () => ClientFrame | null,
    onSent?: (frame: ClientFrame) => void,
  ) => Effect.Effect<boolean>;
}

/**
 * The sync socket. `connect` dials `/api/v1/sync` once and succeeds when the connection is open;
 * it lasts until its scope closes or the server drops it. Reconnecting is the engine's job.
 */
export class SyncSocket extends Context.Service<
  SyncSocket,
  { readonly connect: Effect.Effect<SyncConnection, SyncSocketError, Scope.Scope> }
>()("smartfire/sync/SyncSocket") {
  /** The browser's WebSocket, on the page's own origin (`wss:` under `https:`). */
  static readonly layerWebSocket = Layer.effect(
    SyncSocket,
    Effect.gen(function* () {
      const webSocket = yield* Socket.WebSocketConstructor;

      const connect = Effect.gen(function* () {
        let liveWs: Socket.WebSocketLike | null = null;

        const socket = yield* Socket.fromWebSocket(
          Effect.acquireRelease(
            Effect.sync(() => {
              const ws = webSocket(syncUrl());

              liveWs = ws;

              return ws;
            }),
            (ws) =>
              Effect.sync(() => {
                if (liveWs === ws) {
                  liveWs = null;
                }

                ws.close(1000);
              }),
          ),
        );

        const pull = yield* Socket.readerString(socket);
        // Drop late frames once our scope starts closing (this finalizer runs before the socket's).
        let open = true;

        yield* Effect.addFinalizer(() =>
          Effect.sync(() => {
            open = false;
          }),
        );

        const texts = Stream.fromPull(Effect.succeed(pull)).pipe(
          Stream.mapError((error) => new SyncSocketError({ reason: error.message })),
        );

        const sendIf = (
          produce: () => ClientFrame | null,
          onSent?: (frame: ClientFrame) => void,
        ): Effect.Effect<boolean> =>
          Effect.sync(() => {
            if (!open || liveWs === null || liveWs.readyState !== 1) {
              return false;
            }

            const frame = produce();

            if (frame === null) {
              return false;
            }

            try {
              liveWs.send(encodeClientFrame(frame));
              onSent?.(frame);

              return true;
            } catch {
              return false;
            }
          });

        return {
          incoming: decodeFrames(texts),
          send: (frame: ClientFrame) => Effect.asVoid(sendIf(() => frame)),
          sendIf,
        } satisfies SyncConnection;
      }).pipe(
        Effect.catchTag("SocketError", (error) =>
          Effect.fail(new SyncSocketError({ reason: error.message })),
        ),
      );

      return SyncSocket.of({ connect });
    }),
  ).pipe(Layer.provide(Socket.layerWebSocketConstructorGlobal));
}

/** `ws(s)://<this host>/api/v1/sync`. */
function syncUrl(): string {
  const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";

  return `${protocol}//${window.location.host}/api/v1/sync`;
}
