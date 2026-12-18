# How celltrunk works

## The pieces

The engine (`gateway-core`) sits between two backends:

- a **SIP backend**, which is baresip driven over `ctrl_tcp` (`baresip-ctrl`);
- a **cellular backend**: the phone through PipeWire or oFono (`cellular-linux`), or
  the fake phone (`cellular-mock`).

Each backend turns what happens on its side into events. The engine feeds every
event to a state machine (`fsm.rs`), which returns the actions to take, and the
engine carries them out. The state machine does no I/O, so the hard cases are
plain unit tests: a CANCEL arriving as the phone answers, a call ringing in while
one is being dialled out, both sides hanging up at once, baresip restarting, and
Bluetooth dropping mid-call.

## The state machine

There is one line, so there is one call at a time. The states are `Idle`,
`OutboundDialing`, `OutboundAlerting`, `InboundRinging`, `Active` and `HangingUp`.

"Outbound" means the SIP server sent the call (the phone dials out); "inbound"
means the phone rang (celltrunk calls the server).

| In | When | Goes to | Does |
|---|---|---|---|
| `Idle` | INVITE from the server, phone ready | `OutboundDialing` | dial on the phone |
| `Idle` | INVITE from the server, no phone | `Idle` | reject with 503 |
| `Idle` | the phone rings | `InboundRinging` | send an INVITE to the server |
| any other state | another INVITE | unchanged | reject it with 486 |
| any other state | the phone rings again (call waiting) | unchanged | reject that call on the phone |
| `OutboundDialing` | the callee's phone rings | `OutboundAlerting` | |
| dialing or alerting | the callee answers | `Active` | answer the SIP call (200 OK) |
| dialing or alerting | the phone call ends | `HangingUp` | reject the SIP call with the inferred cause |
| dialing or alerting | the server cancels | `HangingUp` | hang up the phone |
| `InboundRinging` | the server answers | `Active` | answer on the phone |
| `InboundRinging` | the caller gives up | `HangingUp` | cancel the SIP call |
| `Active` | DTMF on either side | `Active` | send it to the other side |
| `Active` | either side hangs up | `HangingUp` | hang up the other side |
| `HangingUp` | both sides confirm | `Idle` | |
| `HangingUp` | `hangup_timeout_secs` passes | `Idle` | hang up everything on both sides |
| any but `Idle` | Bluetooth drops | `HangingUp` | end the SIP call with 503 |
| any but `Idle` | baresip goes away | `HangingUp` | hang up the phone |

## Why a call ended

HFP reports call states (`incoming`, `dialing`, `alerting`, `active`,
`disconnected`) but never a cause. When an outbound call ends before it is
answered, the PipeWire backend guesses from the last state and the time spent in it:

| Ended while | After | Cause | SIP status |
|---|---|---|---|
| answered, or ringing in | any time | normal clearing | BYE, or 480 if not yet answered |
| alerting | under 25 s | busy | 486 |
| alerting | 25 s or more | no answer | 480 |
| dialing, before any audio | under 1.5 s | temporary failure | 503 |
| dialing, otherwise | | busy | 486 |

The 25 seconds and 1.5 seconds were tuned on a single mobile network.
They are constants in `cellular-linux/src/pipewire.rs`; other networks may need
different ones.

baresip's `/hangup` command takes a status code and reason phrase but cannot add a
`Reason` header, so the Q.850 cause stays inside celltrunk.

## Talking to baresip

`ctrl_tcp` carries JSON in netstrings (`<length>:<json>,`). In baresip's config,
`ctrl_tcp_listen` must come before `module_app ctrl_tcp.so`, or the module starts on
its default port.

| To | celltrunk sends |
|---|---|
| answer a call | `callfind <id>`, then `accept` |
| reject a call | `callfind <id>`, then `hangup scode=486` (the reason phrase must be one word) |
| hang up | `callfind <id>`, then `hangup` |
| call the server | `uanew` for a temporary account with the caller's number, then `dialdir sip:<inbound_did>@<registrar> ... cuser=<caller>`, from the same UDP socket; the account is removed when the call closes |
| send DTMF | `callfind <id>`, then `sndcode <digit>` |
| recover | `hangupall dir=all` |

| baresip event | becomes |
|---|---|
| `REGISTER_OK` / `REGISTER_FAIL` | registered / registration failed |
| `CALL_INCOMING` | an INVITE from the server; the number is the user part of `localuri` |
| `CALL_OUTGOING` | our INVITE to the server is out |
| `CALL_RINGING`, `CALL_PROGRESS` | the server's side is ringing |
| `CALL_ESTABLISHED` | answered |
| `CALL_CLOSED` | the call ended |
| `CALL_DTMF_START` | a DTMF digit from the server |

The account celltrunk writes for baresip uses `catchall=yes`, because the server may
put the dialled number rather than the trunk's username in the Request-URI, and
`answermode=early`, so that the caller hears the mobile network's ringback and
announcements before the call is answered.
