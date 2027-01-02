Added
- Library functions `secondary::run::create` and `advance` for the record of a separate run per request of a secondary user, in `<users>/runs/<request id>/`. A record is made once per request id, for exactly one active sender in that sender's own channel. Nothing starts such a run yet (#13886).
- Registry field `sender_id` (`users/<id>`, optional) in `registry.json`. A missing or malformed one matches no request; the registry stays valid and the old commands ignore it (#13886).
