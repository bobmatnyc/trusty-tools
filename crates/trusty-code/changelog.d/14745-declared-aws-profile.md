Fixed
- `build_llm_client_for_bedrock` builds the live dispatcher on a declared AWS region and profile and, when asked, refuses an undefined profile before any call; `BedrockChatClient::with_profile` and `check_profile`, and `DispatchingLlmClient::with_bedrock`, are the parts. A mock client still wins ([#14745](https://github.com/bobmatnyc/trusty-tools/issues/14745)).
