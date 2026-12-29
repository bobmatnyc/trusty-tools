Fixed
- An assistant's declared `[llm].aws_profile` and `[llm].aws_region` now reach its Bedrock client. The profile was parsed and merged but never used, so the AWS default chain signed every call; a declared profile that is not defined now fails the engine at start with an error naming it ([#14745](https://github.com/bobmatnyc/trusty-tools/issues/14745)).
