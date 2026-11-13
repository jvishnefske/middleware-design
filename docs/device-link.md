# Device Link

This note describes how the browser frontend talks to a device running the generated model, either the RP2040 firmware or the host simulator. The link is QM diagnostic tooling (see `docs/safety-manual.md` section 10). The authoritative definitions are the rustdoc of `middleware-link`, which the tests check; this page only gives the overview.

## Transport

The RP2040 enumerates over USB as a CDC-NCM network adapter with VID:PID `c0de:cafe`. The device has the link-local address 169.254.1.61 and runs a small DHCP responder that gives the host an address on the same link, so no manual network setup is needed. The device offers no router or DNS, so the host's default route is unchanged.

The device serves a WebSocket on TCP port 80 at path `/ws`. The simulator serves the same protocol on `127.0.0.1:8765` at `/ws`. Both follow RFC 6455 with these limits:

- the upgrade request, headers included, must fit in 1024 bytes;
- a browser connection is accepted only if its `Origin` is in the server's allowlist. The default allowlist is the address that `trunk serve` uses (`http://127.0.0.1:8080` and `http://localhost:8080`). A request without `Origin` comes from a non-browser client and is accepted;
- only unfragmented binary messages carry link data. Ping is answered with Pong, and Close with Close;
- a frame whose declared length exceeds the receive buffer is rejected from its header alone, and the connection is closed.

The frontend is served from the host, not from the device, because the validator bundle does not fit next to the firmware in the RP2040's 2 MB flash.

## Messages

Each WebSocket binary message holds exactly one link frame: a CBOR `FrameHeader` (message type, 16-bit sequence number and payload length), followed by the CBOR payload. The WebSocket message boundary is the frame boundary, so there is no further framing. A frame with missing or extra bytes, or with an unknown message type, is rejected. The largest link frame is 72 bytes.

| Type id | Message | Direction | Content |
|---|---|---|---|
| 0 | `ControlTelemetry` | device to browser | time, setpoint, measurement, output, error |
| 1 | `PidTelemetry` | device to browser | proportional, integral and derivative terms |
| 2 | `StateMachineTelemetry` | device to browser | machine id, state id, time in state, time of last transition |
| 3 | `Heartbeat` | device to browser | uptime in milliseconds, once per second |
| 4 | `InjectEvent` | browser to device | request sequence number, machine id, event id |
| 5 | `Ack` | device to browser | request sequence number and status |
| 6 | `Hello` | device to browser | model hash, firmware version, number of state machines |

`Hello` is the first message after the handshake. The model hash is FNV-1a 64 over the exact bytes of the YAML model the firmware was built from; the same value is the `MODEL_HASH` constant the code generator emits. The frontend computes the hash of the model it has loaded and warns when the two differ.

State and event ids are the representation values of the generated enums. The device does not send names; the frontend maps ids to names using its own parsed copy of the model, which is why a hash mismatch matters.

## Event injection

The browser sends `InjectEvent` with a sequence number of its choice and waits for the `Ack` with the same number. The status is one of:

- `Accepted`: the generated state machine took a transition;
- `RejectedByFsm`: the event is valid but no transition applies from the current state, or its guard is false;
- `OutOfRange`: the machine id or event id does not exist in the model;
- `Disabled`: the firmware was built without the `event-injection` feature.

If the device's event queue is full, the request is dropped without an `Ack`, and the frontend reports it as timed out. The frontend offers only events that have a transition from the current state, and marks events whose transition has a guard, because the guard can only be evaluated on the device.

## Rates

The control loop runs at 100 Hz. Telemetry is sent at 20 Hz by default (the simulator's `--decimate` option changes this), acknowledgements as soon as the tick that applied the event has run, and heartbeats once per second. In the firmware, when the link is slower than the control loop, the oldest unsent telemetry is dropped so that the control task never waits. The simulator instead writes each message directly, with a one-second write timeout.
