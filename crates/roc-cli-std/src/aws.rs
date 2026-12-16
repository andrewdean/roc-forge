//! Safe (`#![forbid(unsafe_code)]`) AWS SDK for Rust bindings for Roc CLI scripts:
//! - S3 & S3-compatible object storage (AWS S3, `RustFS`, `MinIO` via custom `endpoint_url`)
//! - STS caller identity & validated AWS ARN parsing
//! - EKS cluster discovery & inspection
//! - AWS Secrets Manager secret retrieval

use aws_config::Region;
use aws_credential_types::Credentials;
use aws_sdk_cloudwatchlogs::Client as CloudWatchLogsClient;
use aws_sdk_eks::Client as EksClient;
use aws_sdk_iam::Client as IamClient;
use aws_sdk_s3::Client as S3Client;
use aws_sdk_s3::primitives::ByteStream;
use aws_sdk_secretsmanager::Client as SecretsClient;
use aws_sdk_sts::Client as StsClient;

use crate::runtime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsConfig {
    pub region: String,
    pub endpoint_url: String,
    pub profile: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub force_path_style: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsArn {
    pub raw: String,
    pub partition: String,
    pub service: String,
    pub region: String,
    pub account_id: String,
    pub resource: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub last_modified: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallerIdentity {
    pub account: String,
    pub arn: String,
    pub user_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EksClusterInfo {
    pub name: String,
    pub status: String,
    pub version: String,
    pub endpoint: String,
    pub arn: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3HeadResult {
    pub bucket: String,
    pub key: String,
    pub content_length: u64,
    pub etag: String,
    pub content_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IamRoleInfo {
    pub role_name: String,
    pub arn: String,
    pub path: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IamEvalResult {
    pub action: String,
    pub resource: String,
    pub decision: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CwLogEvent {
    pub timestamp_ms: i64,
    pub log_stream: String,
    pub message: String,
}

/// Build an immutable `AwsConfig` value. Empty strings defer to standard AWS environment/profile
/// resolution (`AWS_REGION`, `AWS_PROFILE`, `~/.aws/config`, IMDS/IRSA).
pub fn config(region: String, endpoint_url: String, profile: String) -> AwsConfig {
    let force_path_style = !endpoint_url.trim().is_empty();
    AwsConfig {
        region,
        endpoint_url,
        profile,
        access_key_id: String::new(),
        secret_access_key: String::new(),
        force_path_style,
    }
}

pub fn with_static_creds(
    mut cfg: AwsConfig,
    access_key_id: String,
    secret_access_key: String,
) -> AwsConfig {
    cfg.access_key_id = access_key_id;
    cfg.secret_access_key = secret_access_key;
    cfg
}

pub fn with_path_style(mut cfg: AwsConfig, force_path_style: bool) -> AwsConfig {
    cfg.force_path_style = force_path_style;
    cfg
}

/// Parse and validate an AWS ARN (`arn:<partition>:<service>:<region>:<account-id>:<resource>`).
pub fn parse_arn(raw: String) -> Result<AwsArn, String> {
    let mut parts = raw.splitn(6, ':');
    let prefix = parts.next().unwrap_or("");
    let partition = parts.next().unwrap_or("");
    let service = parts.next().unwrap_or("");
    let region = parts.next().unwrap_or("");
    let account_id = parts.next().unwrap_or("");
    let resource = parts.next().unwrap_or("");

    if prefix != "arn" || partition.is_empty() || service.is_empty() || resource.is_empty() {
        return Err(format!(
            "invalid AWS ARN `{raw}` (expected `arn:partition:service:region:account:resource`)"
        ));
    }
    if !matches!(partition, "aws" | "aws-cn" | "aws-us-gov") {
        return Err(format!("unsupported AWS partition `{partition}` in `{raw}`"));
    }
    let partition = partition.to_owned();
    let service = service.to_owned();
    let region = region.to_owned();
    let account_id = account_id.to_owned();
    let resource = resource.to_owned();
    Ok(AwsArn {
        raw,
        partition,
        service,
        region,
        account_id,
        resource,
    })
}

async fn build_sdk_config(cfg: &AwsConfig) -> aws_config::SdkConfig {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !cfg.region.trim().is_empty() {
        loader = loader.region(Region::new(cfg.region.clone()));
    }
    if !cfg.profile.trim().is_empty() {
        loader = loader.profile_name(cfg.profile.clone());
    }
    if !cfg.endpoint_url.trim().is_empty() {
        loader = loader.endpoint_url(cfg.endpoint_url.clone());
    }
    if !cfg.access_key_id.trim().is_empty() {
        let creds = Credentials::new(
            cfg.access_key_id.clone(),
            cfg.secret_access_key.clone(),
            None,
            None,
            "roc-ops-static",
        );
        loader = loader.credentials_provider(creds);
    }
    loader.load().await
}

async fn build_s3_client(cfg: &AwsConfig) -> S3Client {
    let sdk = build_sdk_config(cfg).await;
    let mut s3_builder = aws_sdk_s3::config::Builder::from(&sdk);
    if cfg.force_path_style {
        s3_builder = s3_builder.force_path_style(true);
    }
    S3Client::from_conf(s3_builder.build())
}

pub fn s3_list_buckets(cfg: AwsConfig) -> Result<Vec<String>, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let out = client
            .list_buckets()
            .send()
            .await
            .map_err(|e| format!("s3 list_buckets failed: {e}"))?;
        let mut names: Vec<String> = out
            .buckets()
            .iter()
            .filter_map(|b| b.name().map(ToOwned::to_owned))
            .collect();
        names.sort();
        Ok(names)
    })
}

/// Ensure an S3 bucket exists (`Ok(true)` if newly created, `Ok(false)` if already present).
pub fn s3_ensure_bucket(cfg: AwsConfig, bucket: String) -> Result<bool, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        if client.head_bucket().bucket(&bucket).send().await.is_ok() {
            return Ok(false);
        }
        client
            .create_bucket()
            .bucket(&bucket)
            .send()
            .await
            .map_err(|e| format!("s3 create_bucket `{bucket}`: {e}"))?;
        Ok(true)
    })
}

pub fn s3_list_objects(
    cfg: AwsConfig,
    bucket: String,
    prefix: String,
    max_keys: i32,
) -> Result<Vec<S3Object>, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let mut req = client.list_objects_v2().bucket(&bucket);
        if !prefix.is_empty() {
            req = req.prefix(&prefix);
        }
        if max_keys > 0 {
            req = req.max_keys(max_keys);
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("s3 list_objects `{bucket}/{prefix}`: {e}"))?;
        Ok(out
            .contents()
            .iter()
            .map(|obj| S3Object {
                key: obj.key().unwrap_or("").to_owned(),
                size: u64::try_from(obj.size().unwrap_or(0)).unwrap_or(0),
                etag: obj.e_tag().unwrap_or("").trim_matches('"').to_owned(),
                last_modified: obj
                    .last_modified()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
            })
            .collect())
    })
}

pub fn s3_put_utf8(
    cfg: AwsConfig,
    bucket: String,
    key: String,
    body: String,
    content_type: String,
) -> Result<String, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let mut req = client
            .put_object()
            .bucket(&bucket)
            .key(&key)
            .body(ByteStream::from(body.into_bytes()));
        if !content_type.trim().is_empty() {
            req = req.content_type(content_type);
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("s3 put_object `s3://{bucket}/{key}`: {e}"))?;
        Ok(out.e_tag().unwrap_or("").trim_matches('"').to_owned())
    })
}

pub fn s3_get_utf8(cfg: AwsConfig, bucket: String, key: String) -> Result<String, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let out = client
            .get_object()
            .bucket(&bucket)
            .key(&key)
            .send()
            .await
            .map_err(|e| format!("s3 get_object `s3://{bucket}/{key}`: {e}"))?;
        let bytes = out
            .body
            .collect()
            .await
            .map_err(|e| format!("s3 read body `s3://{bucket}/{key}`: {e}"))?
            .into_bytes();
        String::from_utf8(bytes.to_vec())
            .map_err(|e| format!("s3 object `s3://{bucket}/{key}` is not valid UTF-8: {e}"))
    })
}

pub fn s3_delete_object(cfg: AwsConfig, bucket: String, key: String) -> Result<(), String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        client
            .delete_object()
            .bucket(&bucket)
            .key(&key)
            .send()
            .await
            .map_err(|e| format!("s3 delete_object `s3://{bucket}/{key}`: {e}"))?;
        Ok(())
    })
}

pub fn sts_caller_identity(cfg: AwsConfig) -> Result<CallerIdentity, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = StsClient::new(&sdk);
        let out = client
            .get_caller_identity()
            .send()
            .await
            .map_err(|e| format!("sts get_caller_identity failed: {e}"))?;
        Ok(CallerIdentity {
            account: out.account().unwrap_or("").to_owned(),
            arn: out.arn().unwrap_or("").to_owned(),
            user_id: out.user_id().unwrap_or("").to_owned(),
        })
    })
}

pub fn eks_list_clusters(cfg: AwsConfig) -> Result<Vec<String>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = EksClient::new(&sdk);
        let out = client
            .list_clusters()
            .send()
            .await
            .map_err(|e| format!("eks list_clusters failed: {e}"))?;
        Ok(out.clusters().to_vec())
    })
}

pub fn eks_describe_cluster(cfg: AwsConfig, name: String) -> Result<EksClusterInfo, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = EksClient::new(&sdk);
        let out = client
            .describe_cluster()
            .name(&name)
            .send()
            .await
            .map_err(|e| format!("eks describe_cluster `{name}`: {e}"))?;
        let cluster = out
            .cluster()
            .ok_or_else(|| format!("eks cluster `{name}` missing in response"))?;
        Ok(EksClusterInfo {
            name: cluster.name().unwrap_or(&name).to_owned(),
            status: cluster
                .status()
                .map(|s| s.as_str().to_owned())
                .unwrap_or_default(),
            version: cluster.version().unwrap_or("").to_owned(),
            endpoint: cluster.endpoint().unwrap_or("").to_owned(),
            arn: cluster.arn().unwrap_or("").to_owned(),
        })
    })
}

pub fn secrets_get_string(cfg: AwsConfig, secret_id: String) -> Result<String, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = SecretsClient::new(&sdk);
        let out = client
            .get_secret_value()
            .secret_id(&secret_id)
            .send()
            .await
            .map_err(|e| format!("secretsmanager get_secret_value `{secret_id}`: {e}"))?;
        out.secret_string()
            .map(ToOwned::to_owned)
            .ok_or_else(|| format!("secret `{secret_id}` has no string value"))
    })
}

pub fn s3_head_object(
    cfg: AwsConfig,
    bucket: String,
    key: String,
) -> Result<S3HeadResult, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let out = client
            .head_object()
            .bucket(&bucket)
            .key(&key)
            .send()
            .await
            .map_err(|e| format!("s3 head_object `s3://{bucket}/{key}`: {e}"))?;
        Ok(S3HeadResult {
            bucket,
            key,
            content_length: u64::try_from(out.content_length().unwrap_or(0)).unwrap_or(0),
            etag: out.e_tag().unwrap_or("").trim_matches('"').to_owned(),
            content_type: out.content_type().unwrap_or("").to_owned(),
        })
    })
}

pub fn s3_put_bytes(
    cfg: AwsConfig,
    bucket: String,
    key: String,
    data: Vec<u8>,
) -> Result<String, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let out = client
            .put_object()
            .bucket(&bucket)
            .key(&key)
            .body(ByteStream::from(data))
            .send()
            .await
            .map_err(|e| format!("s3 put_bytes `s3://{bucket}/{key}`: {e}"))?;
        Ok(out.e_tag().unwrap_or("").trim_matches('"').to_owned())
    })
}

pub fn s3_get_bytes(cfg: AwsConfig, bucket: String, key: String) -> Result<Vec<u8>, String> {
    runtime().block_on(async move {
        let client = build_s3_client(&cfg).await;
        let out = client
            .get_object()
            .bucket(&bucket)
            .key(&key)
            .send()
            .await
            .map_err(|e| format!("s3 get_bytes `s3://{bucket}/{key}`: {e}"))?;
        let bytes = out
            .body
            .collect()
            .await
            .map_err(|e| format!("s3 read bytes `s3://{bucket}/{key}`: {e}"))?
            .into_bytes();
        Ok(bytes.to_vec())
    })
}

/// Build a standard `kubectl` kubeconfig YAML for an Amazon EKS cluster from live `DescribeCluster`.
pub fn eks_kubeconfig_yaml(cfg: AwsConfig, cluster_name: String) -> Result<String, String> {
    runtime().block_on(async move {
        let region = if cfg.region.trim().is_empty() {
            "us-east-1".to_owned()
        } else {
            cfg.region.clone()
        };
        let sdk = build_sdk_config(&cfg).await;
        let client = EksClient::new(&sdk);
        let out = client
            .describe_cluster()
            .name(&cluster_name)
            .send()
            .await
            .map_err(|e| format!("eks describe_cluster `{cluster_name}`: {e}"))?;
        let cluster = out
            .cluster()
            .ok_or_else(|| format!("eks cluster `{cluster_name}` missing in response"))?;
        let endpoint = cluster.endpoint().unwrap_or("");
        let ca_data = cluster
            .certificate_authority()
            .and_then(|ca| ca.data())
            .unwrap_or("");
        let arn = cluster.arn().unwrap_or(&cluster_name);
        Ok(format!(
            "apiVersion: v1\nkind: Config\nclusters:\n- cluster:\n    certificate-authority-data: {ca_data}\n    server: {endpoint}\n  name: {arn}\ncontexts:\n- context:\n    cluster: {arn}\n    user: {arn}\n  name: {arn}\ncurrent-context: {arn}\nusers:\n- name: {arn}\n  user:\n    exec:\n      apiVersion: client.authentication.k8s.io/v1beta1\n      command: aws\n      args:\n      - --region\n      - {region}\n      - eks\n      - get-token\n      - --cluster-name\n      - {cluster_name}\n"
        ))
    })
}

pub fn iam_list_roles(cfg: AwsConfig, path_prefix: String) -> Result<Vec<IamRoleInfo>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = IamClient::new(&sdk);
        let mut req = client.list_roles();
        if !path_prefix.trim().is_empty() {
            req = req.path_prefix(&path_prefix);
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("iam list_roles failed: {e}"))?;
        Ok(out
            .roles()
            .iter()
            .map(|r| IamRoleInfo {
                role_name: r.role_name().to_owned(),
                arn: r.arn().to_owned(),
                path: r.path().to_owned(),
                description: r.description().unwrap_or("").to_owned(),
            })
            .collect())
    })
}

pub fn iam_list_role_policies(cfg: AwsConfig, role_name: String) -> Result<Vec<String>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = IamClient::new(&sdk);
        let inline = client
            .list_role_policies()
            .role_name(&role_name)
            .send()
            .await
            .map_err(|e| format!("iam list_role_policies `{role_name}`: {e}"))?;
        let attached = client
            .list_attached_role_policies()
            .role_name(&role_name)
            .send()
            .await
            .map_err(|e| format!("iam list_attached_role_policies `{role_name}`: {e}"))?;
        let mut names: Vec<String> = inline
            .policy_names()
            .iter()
            .map(|n| format!("inline:{n}"))
            .collect();
        names.extend(
            attached
                .attached_policies()
                .iter()
                .filter_map(|p| p.policy_arn().map(|arn| format!("managed:{arn}"))),
        );
        Ok(names)
    })
}

pub fn iam_simulate_principal_policy(
    cfg: AwsConfig,
    policy_source_arn: String,
    action_names: Vec<String>,
    resource_arns: Vec<String>,
) -> Result<Vec<IamEvalResult>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = IamClient::new(&sdk);
        let mut req = client
            .simulate_principal_policy()
            .policy_source_arn(&policy_source_arn)
            .set_action_names(Some(action_names));
        if !resource_arns.is_empty() {
            req = req.set_resource_arns(Some(resource_arns));
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("iam simulate_principal_policy `{policy_source_arn}`: {e}"))?;
        Ok(out
            .evaluation_results()
            .iter()
            .map(|ev| IamEvalResult {
                action: ev.eval_action_name().to_owned(),
                resource: ev.eval_resource_name().unwrap_or("*").to_owned(),
                decision: ev.eval_decision().as_str().to_owned(),
            })
            .collect())
    })
}

pub fn cw_list_log_groups(cfg: AwsConfig, prefix: String) -> Result<Vec<String>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = CloudWatchLogsClient::new(&sdk);
        let mut req = client.describe_log_groups();
        if !prefix.trim().is_empty() {
            req = req.log_group_name_prefix(&prefix);
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("cloudwatchlogs describe_log_groups failed: {e}"))?;
        Ok(out
            .log_groups()
            .iter()
            .filter_map(|g| g.log_group_name().map(ToOwned::to_owned))
            .collect())
    })
}

pub fn cw_filter_log_events(
    cfg: AwsConfig,
    log_group: String,
    filter_pattern: String,
    limit: i32,
) -> Result<Vec<CwLogEvent>, String> {
    runtime().block_on(async move {
        let sdk = build_sdk_config(&cfg).await;
        let client = CloudWatchLogsClient::new(&sdk);
        let mut req = client.filter_log_events().log_group_name(&log_group);
        if !filter_pattern.trim().is_empty() {
            req = req.filter_pattern(&filter_pattern);
        }
        if limit > 0 {
            req = req.limit(limit);
        }
        let out = req
            .send()
            .await
            .map_err(|e| format!("cloudwatchlogs filter_log_events `{log_group}`: {e}"))?;
        Ok(out
            .events()
            .iter()
            .map(|ev| CwLogEvent {
                timestamp_ms: ev.timestamp().unwrap_or(0),
                log_stream: ev.log_stream_name().unwrap_or("").to_owned(),
                message: ev.message().unwrap_or("").to_owned(),
            })
            .collect())
    })
}
