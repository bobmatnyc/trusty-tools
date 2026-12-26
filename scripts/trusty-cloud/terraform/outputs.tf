# #14140: what the assume-role step needs, and what the policy allows (for review).

output "role_arn" {
  description = "Role to assume with --duration-seconds 1800."
  value       = aws_iam_role.model.arn
}

output "role_name" {
  value = aws_iam_role.model.name
}

output "allowed_resources" {
  description = "The only ARNs bedrock:InvokeModel* may name."
  value       = concat(local.profile_arns, local.model_arns)
}

output "expires_at" {
  value = var.expires_at
}
