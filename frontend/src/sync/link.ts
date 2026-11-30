import { Context, Effect, Layer, PubSub, Stream } from "effect";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { keyedSerial } from "./serial.ts";
import type { SyncConnection } from "./socket.ts";

/** Frame writer passed into `SyncLink.attach`'s greeting under the link permit. */
export interface SyncSender {
  readonly send: (frame: ClientFrame) => Effect.Effect<void>;
  readonly sendIf: (
    produce: () => ClientFrame | null,
    onSent?: (frame: ClientFrame) => void,
  ) => Effect.Effect<boolean>;
}

const writeIf = (
  connection: SyncConnection,
  produce: () => ClientFrame | null,
  onSent?: (frame: ClientFrame) => void,
): Effect.Effect<boolean> => {
  if (connection.sendIf !== undefined) {
    return connection.sendIf(produce, onSent);
  }

  return Effect.suspend(() => {
    const frame = produce();

    if (frame === null) {
      return Effect.succeed(false);
    }

    return connection.send(frame).pipe(
      Effect.map(() => {
        onSent?.(frame);

        return true;
      }),
    );
  });
};

/**
 * The current connection, if any, as the rest of the engine sees it. Frames sent while there is
 * none are dropped: the next `hello` carries the topics, and typing or presence would be stale.
 * Attaching runs the greeting (`hello` first) before any other frame can go out.
 */
export class SyncLink extends Context.Service<
  SyncLink,
  {
    readonly send: (frame: ClientFrame) => Effect.Effect<void>;
    /**
     * Evaluates `produce` and writes the frame in the same synchronous operation under the link
     * permit (no Effect yield boundary between check and `ws.send`). `onSent` runs only after the
     * write completes.
     */
    readonly sendIf: (
      produce: () => ClientFrame | null,
      onSent?: (frame: ClientFrame) => void,
    ) => Effect.Effect<boolean>;
    /**
     * Makes `connection` current, after `greet` writes the initial frames under the link permit.
     * Passing `sender` lets later greeting frames (like `present`) recheck live state atomically
     * with the socket write after `hello`.
     */
    readonly attach: (
      connection: SyncConnection,
      greet: (sender: SyncSender) => Effect.Effect<void>,
    ) => Effect.Effect<void>;
    readonly detach: Effect.Effect<void>;
    readonly isConnected: Effect.Effect<boolean>;
    /** Emits each time a connection becomes current (after its greeting went out). */
    readonly attached: Stream.Stream<void>;
  }
>()("smartfire/sync/SyncLink") {
  static readonly layer = Layer.effect(
    SyncLink,
    Effect.gen(function* () {
      let current: SyncConnection | null = null;
      const lock = keyedSerial<0>();
      const attachments = yield* PubSub.unbounded<void>();

      const send = (frame: ClientFrame) =>
        lock.run(
          0,
          Effect.suspend(() => (current === null ? Effect.void : current.send(frame))),
        );

      const sendIf = (produce: () => ClientFrame | null, onSent?: (frame: ClientFrame) => void) =>
        lock.run(
          0,
          Effect.suspend(() =>
            current === null ? Effect.succeed(false) : writeIf(current, produce, onSent),
          ),
        );

      const attach = (
        connection: SyncConnection,
        greet: (sender: SyncSender) => Effect.Effect<void>,
      ) =>
        lock.run(
          0,
          Effect.gen(function* () {
            const sender: SyncSender = {
              send: connection.send,
              sendIf: (produce, onSent) => writeIf(connection, produce, onSent),
            };

            yield* greet(sender);
            current = connection;
            yield* PubSub.publish(attachments, undefined);
          }),
        );

      return SyncLink.of({
        send,
        sendIf,
        attach,
        detach: lock.run(
          0,
          Effect.sync(() => {
            current = null;
          }),
        ),
        isConnected: Effect.sync(() => current !== null),
        attached: Stream.fromPubSub(attachments),
      });
    }),
  );
}
