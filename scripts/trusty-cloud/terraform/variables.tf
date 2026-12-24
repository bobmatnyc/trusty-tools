# #14140: inputs of the temporary model role. Every account- or run-specific value is a variable.

variable "run_id" {
  description = "Run id; the role is named tc-live-<run_id>."
  type        = string
  validation {
    condition     = can(regex("^[a-z0-9-]{1,40}$", var.run_id))
    error_message = "run_id must be 1-40 characters of a-z, 0-9 and '-'."
  }
}

variable "trusted_principal_arn" {
  description = "The only principal allowed to assume the role: the caller's dev identity ARN (aws sts get-caller-identity)."
  type        = string
  validation {
    condition     = can(regex("^arn:aws[a-z-]*:(iam|sts)::[0-9]+:", var.trusted_principal_arn))
    error_message = "trusted_principal_arn must be an IAM or STS principal ARN."
  }
}

variable "expires_at" {
  description = "UTC time (RFC 3339, ending in Z) after which the role denies everything: launch + 35 min."
  type        = string
  validation {
    condition     = can(formatdate("YYYY", var.expires_at)) && endswith(var.expires_at, "Z")
    error_message = "expires_at must be an RFC 3339 UTC time such as 2026-12-23T22:35:00Z."
  }
}

variable "aws_region" {
  description = "Region the provider and the signer call (the inference profile's source region)."
  type        = string
}

variable "inference_profile_id" {
  description = "The one inference profile the role may invoke."
  type        = string
  default     = "us.amazon.ergo-1.0"
}

variable "foundation_model_id" {
  description = "The foundation model behind the profile."
  type        = string
  default     = "amazon.ergo-1.0"
}

variable "model_regions" {
  description = "Regions the profile routes to. Empty: read them from the inference profile (bedrock:GetInferenceProfile)."
  type        = list(string)
  default     = []
}

variable "task" {
  description = "Task tag value."
  type        = string
  default     = "trusty-cloud-live"
}

variable "check_expiry_window" {
  description = "Refuse a plan whose expires_at is past or more than 40 min away. Set false only for destroy."
  type        = bool
  default     = true
}
