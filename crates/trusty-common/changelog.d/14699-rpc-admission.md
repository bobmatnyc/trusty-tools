Added
- `uds::server::RpcAdmission` and `RpcRouter::admission`: one check every request passes before any handler (unary, stream or fallback), given the connection peer read at accept; `RpcRouter::dispatch_streaming_from` takes that peer as a value (refs [#14699](https://github.com/bobmatnyc/trusty-tools/issues/14699))
