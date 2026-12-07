Fixed

- A Bedrock review on Amazon Ergo (`us.amazon.ergo-1.0` and its other region and ARN forms) no longer sends `temperature`, which Ergo rejects with HTTP 400, so review calls to Ergo no longer fail. Claude, Nova and other models keep their temperature (#12453).
