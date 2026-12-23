//! SSH の認証（パスワード・秘密鍵・SSH Agent）。

use super::*;

pub(super) fn auth_failed(
    context: impl std::fmt::Display,
    e: impl std::fmt::Display,
) -> TerminalError {
    TerminalError::AuthenticationFailed(format!("{context}: {e}"))
}

pub(super) async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    auth: &SshAuth,
) -> Result<(), TerminalError> {
    let result = match auth {
        SshAuth::Password(password) => handle
            .authenticate_password(user, password.as_str())
            .await
            .map_err(|e| auth_failed("パスワード認証", e))?,
        SshAuth::PrivateKey { path, passphrase } => {
            authenticate_with_key(
                handle,
                user,
                path,
                passphrase.as_deref().map(String::as_str),
            )
            .await?
        }
        SshAuth::Agent => authenticate_with_agent(handle, user).await?,
    };
    if result.success() {
        Ok(())
    } else {
        Err(TerminalError::AuthenticationFailed(format!(
            "サーバーが {user} の認証を拒否しました"
        )))
    }
}

/// 秘密鍵ファイルで公開鍵認証する。
pub(super) async fn authenticate_with_key(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    path: &std::path::Path,
    passphrase: Option<&str>,
) -> Result<client::AuthResult, TerminalError> {
    let key = load_secret_key(path, passphrase)
        .map_err(|e| auth_failed(format!("秘密鍵 {} の読み込み", path.display()), e))?;
    let hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(|e| auth_failed("RSAハッシュの選択", e))?
        .flatten();
    handle
        .authenticate_publickey(
            user,
            russh::keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash),
        )
        .await
        .map_err(|e| auth_failed("公開鍵認証", e))
}

/// 踏み台を認証する。SSH Agent → 設定の鍵 → 目的のホストと同じ鍵、の順に試す。
///
/// 目的のホストのパスワードは、踏み台には使わない（別のホストへ漏らさないため）。
pub(super) async fn authenticate_jump(
    handle: &mut Handle<ClientHandler>,
    hop: &JumpHost,
    target_auth: &SshAuth,
) -> Result<(), TerminalError> {
    let mut tried: Vec<String> = Vec::new();
    // Agent が無い・鍵がない場合は、黙って次の方法へ進む。
    match authenticate_with_agent(handle, &hop.username).await {
        Ok(result) if result.success() => return Ok(()),
        Ok(_) => tried.push("SSH Agent".into()),
        Err(_) => {}
    }
    let mut candidates: Vec<(&std::path::Path, Option<&str>)> = hop
        .identity_files
        .iter()
        .map(|p| (p.as_path(), None))
        .collect();
    if let SshAuth::PrivateKey { path, passphrase } = target_auth {
        candidates.push((path.as_path(), passphrase.as_deref().map(String::as_str)));
    }
    for (path, passphrase) in candidates {
        if !path.exists() {
            continue;
        }
        match authenticate_with_key(handle, &hop.username, path, passphrase).await {
            Ok(result) if result.success() => return Ok(()),
            Ok(_) => tried.push(path.display().to_string()),
            // 読み込めない鍵（パスフレーズつき等）は飛ばす。
            Err(_) => tried.push(format!("{}（読み込めません）", path.display())),
        }
    }
    let tried = if tried.is_empty() {
        "使える鍵がありません".to_owned()
    } else {
        tried.join(", ")
    };
    Err(TerminalError::AuthenticationFailed(format!(
        "踏み台 {}:{} の認証に失敗しました（試した方法: {tried}）",
        hop.host, hop.port
    )))
}

pub(super) async fn authenticate_with_agent(
    handle: &mut Handle<ClientHandler>,
    user: &str,
) -> Result<client::AuthResult, TerminalError> {
    let mut agent = russh::keys::agent::client::AgentClient::connect_env()
        .await
        .map_err(|e| auth_failed("SSH Agentへの接続", e))?;
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| auth_failed("SSH Agentの鍵一覧の取得", e))?;
    let mut last = None;
    for identity in identities {
        let Some(key) = agent_public_key(&identity) else {
            continue;
        };
        let result = handle
            .authenticate_publickey_with(user, key, None, &mut agent)
            .await
            .map_err(|e| auth_failed("SSH Agentによる認証", e))?;
        let success = result.success();
        last = Some(result);
        if success {
            break;
        }
    }
    last.ok_or_else(|| {
        TerminalError::AuthenticationFailed("SSH Agentに利用可能な鍵がありません".into())
    })
}

pub(super) fn agent_public_key(identity: &russh::keys::agent::AgentIdentity) -> Option<PublicKey> {
    match identity {
        russh::keys::agent::AgentIdentity::PublicKey { key, .. } => Some(key.clone()),
        _ => None,
    }
}
