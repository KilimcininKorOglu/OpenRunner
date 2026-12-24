//! The github.com API calls of a GitHub App: the exchange that ends its
//! creation from a manifest, its installations, an installation token, the
//! repositories that token may see, and a registration or remove token for
//! one of them.

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue};
use reqwest::{Client, Method, Url};
use serde::Deserialize;

use crate::github::{
    self, ATTEMPTS, Api, GitHubUrl, RequestError, Scope, Secret, TokenAnswer, TokenKind,
};
use crate::http;
use crate::retry;

/// The most repositories that one installation is read for.
pub const REPOSITORY_LIMIT: usize = 1000;

/// The repositories and the installations of one answer.
const PAGE_SIZE: usize = 100;

/// The longest code of a manifest that is sent.
const CODE_LIMIT: usize = 128;

const GITHUB_JSON: &str = "application/vnd.github+json";
const API_VERSION: (&str, &str) = ("X-GitHub-Api-Version", "2022-11-28");

/// A GitHub App as its creation answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppRegistration {
    pub id: u64,
    pub client_id: String,
    /// The name in the addresses of the App.
    pub slug: String,
    /// The account that owns the App.
    pub owner: String,
    /// The private key as PEM text.
    pub pem: Secret,
}

/// An account that installed the App.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub id: u64,
    pub account: String,
}

#[derive(Deserialize)]
struct Account {
    login: String,
}

#[derive(Deserialize)]
struct RegistrationAnswer {
    id: u64,
    client_id: String,
    slug: String,
    owner: Account,
    pem: String,
}

#[derive(Deserialize)]
struct InstallationAnswer {
    id: u64,
    account: Account,
}

#[derive(Deserialize)]
struct RepositoriesAnswer {
    total_count: usize,
    repositories: Vec<RepositoryAnswer>,
}

#[derive(Deserialize)]
struct RepositoryAnswer {
    name: String,
    owner: Account,
}

impl Api {
    /// Exchanges the `code` that ends the creation of an App from a manifest
    /// for the App and its private key. The call needs no authorization.
    ///
    /// # Errors
    ///
    /// Refuses a code that is no single path part before any request, and
    /// fails when every attempt fails, at once on 404, and when the answer
    /// has no key.
    pub async fn convert_manifest(
        &self,
        client: &Client,
        code: &str,
    ) -> Result<AppRegistration, RequestError> {
        if !is_code(code) {
            let endpoint = self.endpoint("app-manifests")?;
            return Err(github::invalid(&endpoint, "the code is not one of GitHub"));
        }
        let endpoint = self.endpoint(&format!("app-manifests/{code}/conversions"))?;
        let answer: RegistrationAnswer = self.call(client, Method::POST, &endpoint, None).await?;
        let pem = github::non_empty(&endpoint, Some(answer.pem), "the answer has no key")?;
        Ok(AppRegistration {
            id: answer.id,
            client_id: answer.client_id,
            slug: answer.slug,
            owner: answer.owner.login,
            pem,
        })
    }

    /// The first installations of the App that signed `assertion`.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails and at once on 404.
    pub async fn app_installations(
        &self,
        client: &Client,
        assertion: &Secret,
    ) -> Result<Vec<Installation>, RequestError> {
        let endpoint = self.endpoint(&format!("app/installations?per_page={PAGE_SIZE}"))?;
        let answer: Vec<InstallationAnswer> = self
            .call(client, Method::GET, &endpoint, Some(assertion))
            .await?;
        Ok(answer
            .into_iter()
            .map(|installation| Installation {
                id: installation.id,
                account: installation.account.login,
            })
            .collect())
    }

    /// A token that acts as the installation `installation` for one hour.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, and when the answer
    /// has no token.
    pub async fn installation_token(
        &self,
        client: &Client,
        assertion: &Secret,
        installation: u64,
    ) -> Result<Secret, RequestError> {
        let endpoint = self.endpoint(&format!("app/installations/{installation}/access_tokens"))?;
        let answer: TokenAnswer = self
            .call(client, Method::POST, &endpoint, Some(assertion))
            .await?;
        github::non_empty(&endpoint, answer.token, "the answer has no token")
    }

    /// The addresses of the repositories that the installation of `token`
    /// may see.
    ///
    /// # Errors
    ///
    /// Fails when a call fails, when a name is not the name of a repository,
    /// and when there are more than [`REPOSITORY_LIMIT`] repositories.
    pub async fn installation_repositories(
        &self,
        client: &Client,
        token: &Secret,
    ) -> Result<Vec<GitHubUrl>, RequestError> {
        let mut found = Vec::new();
        for page in 1..=REPOSITORY_LIMIT / PAGE_SIZE {
            let endpoint = self.endpoint(&format!(
                "installation/repositories?per_page={PAGE_SIZE}&page={page}"
            ))?;
            let answer: RepositoriesAnswer = self
                .call(client, Method::GET, &endpoint, Some(token))
                .await?;
            if answer.total_count > REPOSITORY_LIMIT {
                return Err(github::invalid(
                    &endpoint,
                    "there are too many repositories",
                ));
            }
            let is_last = answer.repositories.len() < PAGE_SIZE;
            for repository in answer.repositories {
                found.push(repository_url(&endpoint, &repository)?);
            }
            if is_last || found.len() >= answer.total_count {
                return Ok(found);
            }
        }
        Ok(found)
    }

    /// A registration or remove token for `url`, asked as an installation.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, and when the answer
    /// has no token.
    pub async fn app_runner_token(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        kind: TokenKind,
    ) -> Result<Secret, RequestError> {
        let endpoint = self.endpoint(&format!(
            "{}/actions/runners/{}",
            url.api_path(),
            kind.path()
        ))?;
        let answer: TokenAnswer = self
            .call(client, Method::POST, &endpoint, Some(token))
            .await?;
        github::non_empty(&endpoint, answer.token, "the answer has no token")
    }

    async fn call<T: for<'de> Deserialize<'de>>(
        &self,
        client: &Client,
        method: Method,
        endpoint: &Url,
        bearer: Option<&Secret>,
    ) -> Result<T, RequestError> {
        let authorization = bearer
            .map(|token| bearer_auth(endpoint, token))
            .transpose()?;
        retry::with_retries(ATTEMPTS, self.wait, async |attempt| {
            let mut request =
                retry::marked(client.request(method.clone(), endpoint.clone()), attempt)
                    .header(ACCEPT, GITHUB_JSON)
                    .header(API_VERSION.0, API_VERSION.1)
                    .timeout(http::REQUEST_TIMEOUT);
            if let Some(authorization) = &authorization {
                request = request.header(AUTHORIZATION, authorization.clone());
            }
            let response = request
                .send()
                .await
                .map_err(|source| github::transport(endpoint, source))?;
            github::json(endpoint, response).await
        })
        .await
    }
}

/// Whether `code` is one path part of letters, digits, `-` and `_`.
fn is_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= CODE_LIMIT
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// The address of `repository`, refused when its names do not form one.
fn repository_url(
    endpoint: &Url,
    repository: &RepositoryAnswer,
) -> Result<GitHubUrl, RequestError> {
    let text = format!(
        "https://github.com/{}/{}",
        repository.owner.login, repository.name
    );
    GitHubUrl::parse(&text)
        .ok()
        .filter(|url| matches!(url.scope(), Scope::Repository { .. }))
        .ok_or_else(|| github::invalid(endpoint, "a name is not the name of a repository"))
}

/// `Bearer {token}`, marked sensitive so reqwest never prints it.
fn bearer_auth(endpoint: &Url, token: &Secret) -> Result<HeaderValue, RequestError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose())).map_err(|_| {
        github::invalid(endpoint, "the token holds characters a header cannot carry")
    })?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
#[path = "github_app_tests.rs"]
mod tests;
