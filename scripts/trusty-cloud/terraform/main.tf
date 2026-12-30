# #14140: one IAM role and its inline policy; nothing else (no EC2, VPC, bucket or log group).

data "aws_caller_identity" "current" {}

data "aws_partition" "current" {}

# Read only when model_regions is empty: the profile lists the foundation-model ARN of every region it routes to.
data "aws_bedrock_inference_profile" "ergo" {
  count                = length(var.model_regions) == 0 ? 1 : 0
  inference_profile_id = var.inference_profile_id
}

locals {
  partition = data.aws_partition.current.partition
  account   = data.aws_caller_identity.current.account_id
  regions = length(var.model_regions) > 0 ? var.model_regions : distinct([
    for m in data.aws_bedrock_inference_profile.ergo[0].models : split(":", m.model_arn)[3]
  ])
  profile_arns = [
    for r in distinct(concat([var.aws_region], local.regions)) :
    "arn:${local.partition}:bedrock:${r}:${local.account}:inference-profile/${var.inference_profile_id}"
  ]
  model_arns = [
    for r in local.regions : "arn:${local.partition}:bedrock:${r}::foundation-model/${var.foundation_model_id}"
  ]
  tags = {
    Project   = "trusty-cloud"
    Task      = var.task
    Run       = var.run_id
    ExpiresAt = var.expires_at
  }
}

data "aws_iam_policy_document" "trust" {
  statement {
    sid     = "OnlyTheCallerUntilExpiry"
    effect  = "Allow"
    actions = ["sts:AssumeRole"]
    principals {
      type        = "AWS"
      identifiers = [var.trusted_principal_arn]
    }
    condition {
      test     = "DateLessThan"
      variable = "aws:CurrentTime"
      values   = [var.expires_at]
    }
  }
}

data "aws_iam_policy_document" "invoke" {
  statement {
    sid       = "InvokeErgoOnly"
    effect    = "Allow"
    actions   = ["bedrock:InvokeModel", "bedrock:InvokeModelWithResponseStream"]
    resources = concat(local.profile_arns, local.model_arns)
  }
  statement {
    sid       = "DenyAllAfterExpiry"
    effect    = "Deny"
    actions   = ["*"]
    resources = ["*"]
    condition {
      test     = "DateGreaterThan"
      variable = "aws:CurrentTime"
      values   = [var.expires_at]
    }
  }
}

resource "aws_iam_role" "model" {
  name                 = "tc-live-${var.run_id}"
  description          = "trusty-cloud live run ${var.run_id}: Bedrock ${var.inference_profile_id} only, until ${var.expires_at}"
  assume_role_policy   = data.aws_iam_policy_document.trust.json
  max_session_duration = 3600 # the minimum AWS allows; the session itself is requested for 1800 s
  tags                 = local.tags

  lifecycle {
    precondition {
      condition     = !var.check_expiry_window || (timecmp(var.expires_at, plantimestamp()) > 0 && timecmp(var.expires_at, timeadd(plantimestamp(), "40m")) <= 0)
      error_message = "expires_at must be in the future and at most 40 minutes after the plan (launch + 35 min)."
    }
  }
}

resource "aws_iam_role_policy" "invoke" {
  name   = "tc-live-${var.run_id}-invoke"
  role   = aws_iam_role.model.id
  policy = data.aws_iam_policy_document.invoke.json
}
