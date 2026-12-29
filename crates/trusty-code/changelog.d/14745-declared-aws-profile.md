Fixed
- `build_llm_client_for_bedrock` and `DispatchingLlmClient::with_bedrock` build the Bedrock transport on a declared AWS region and profile, and refuse an undefined profile before any call; a mock client still wins ([#14745](https://github.com/bobmatnyc/trusty-tools/issues/14745)).
