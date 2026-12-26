# #14140: temporary model role for one live trusty-cloud run.
# State is local and per run: init with -backend-config="path=<run dir>/terraform.tfstate" and TF_DATA_DIR in the
# run dir (see README.md). Nothing here names an account, profile or region-specific ARN.
terraform {
  required_version = ">= 1.5.0" # plantimestamp() in the expiry precondition

  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = ">= 5.80.0, < 7.0.0" # data.aws_bedrock_inference_profile
    }
  }

  backend "local" {}
}

provider "aws" {
  region = var.aws_region
  # Credentials and account come from the caller's short-lived sign-in (AWS_PROFILE or env), never from this module.
}
