import { Context, Effect, Layer, PubSub, Ref, Stream } from "effect";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import { keyedSerial } from "./serial.ts";
import type { SyncConnection } from "./socket.ts";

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
     * Computes a frame under the link permit right before writing it to the current connection, or
     * skips writing when `produce` returns `null` (or when no connection is attached).
     */
    readonly sendIf: (produce: Effect.Effect<ClientFrame | null>) => Effect.Effect<void>;
    /**
     * Makes `connection` current, after `greet` writes the initial frames under the link permit.
     * Passing `send` lets later greeting frames (like `present`) recheck live state after `hello`.
     */
    readonly attach: (
      connection: SyncConnection,
      greet: (send: (frame: ClientFrame) => Effect.Effect<void>) => Effect.Effect<void>,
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
      const current = yield* Ref.make<SyncConnection | null>(null);
      const lock = keyedSerial<0>();
      const attachments = yield* PubSub.unbounded<void>();

      const send = (frame: ClientFrame) =>
        lock.run(
          0,
          Effect.flatMap(Ref.get(current), (connection) =>
            connection === null ? Effect.void : connection.send(frame),
          ),
        );

      const sendIf = (produce: Effect.Effect<ClientFrame | null>) =>
        lock.run(
          0,
          Effect.gen(function* () {
            const connection = yield* Ref.get(current);

            if (connection === null) {
              return;
            }

            const frame = yield* produce;

            if (frame === null) {
              return;
            }

            yield* connection.send(frame);
          }),
        );

      const attach = (
        connection: SyncConnection,
        greet: (send: (frame: ClientFrame) => Effect.Effect<void>) => Effect.Effect<void>,
      ) =>
        lock.run(
          0,
          Effect.gen(function* () {
            yield* greet(connection.send);
            yield* Ref.set(current, connection);
            yield* PubSub.publish(attachments, undefined);
          }),
        );

      return SyncLink.of({
        send,
        sendIf,
        attach,
        detach: lock.run(0, Ref.set(current, null)),
        isConnected: Effect.map(Ref.get(current), (connection) => connection !== null),
        attached: Stream.fromPubSub(attachments),
      });
    }),
  );
}
