Fixed

- The Metro-North train tools read the MTA feed at its current path,
  `https://api-endpoint.mta.info/Dataservice/mtagtfsfeeds/mnr%2Fgtfs-mnr`
  ([#12679](https://github.com/bobmatnyc/trusty-tools/issues/12679)). The old
  default, `Dataservice/mnrtrpke.pb`, answers HTTP 403 `Missing Authentication
  Token`, so every schedule and alert call failed. `%2F` is part of the path
  and is sent as written. `IZZIE_MNR_GTFS_RT_URL` still overrides the default,
  and `MTA_API_KEY` is still sent as `x-api-key` only when set.
