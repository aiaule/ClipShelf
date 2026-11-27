use crate::store::Result;
use reqwest::{Client, Response, Url};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

pub(crate) async fn limited_body(response: &mut Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err("响应内容过大".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn media_type(response: &Response) -> &str {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or("")
        .trim()
}

fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, third, _] = ip.octets();
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && first != 0
                && first < 224
                && !(first == 100 && (64..128).contains(&second))
                && !(first == 192 && second == 0 && matches!(third, 0 | 2))
                && !(first == 192 && second == 88 && third == 99)
                && !(first == 198 && matches!(second, 18 | 19))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] & 0xe000 == 0x2000
                && segments[0] != 0x2002
                && !(segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8))
                && segments[0] != 0x3fff
        }
    }
}

pub(crate) async fn fetch(address: Url) -> Result<Response> {
    fetch_with(address, false).await
}

pub(crate) async fn fetch_for_icon(address: Url) -> Result<Response> {
    fetch_with(address, true).await
}

fn resolved_address_allowed(address: &Url, ip: IpAddr, for_icon: bool) -> bool {
    public_ip(ip)
        || (for_icon
            && address.scheme() == "https"
            && address.port_or_known_default() == Some(443)
            && matches!(address.host(), Some(url::Host::Domain(_)))
            && matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [198, 18 | 19, ..])))
}

async fn fetch_with(mut address: Url, for_icon: bool) -> Result<Response> {
    for _ in 0..4 {
        if !address.username().is_empty() || address.password().is_some() {
            return Err("不读取网址中含有凭据的网页".into());
        }
        let port = address.port_or_known_default().ok_or("网页地址没有端口")?;
        if !matches!((address.scheme(), port), ("http", 80) | ("https", 443)) {
            return Err("网页不在标准 HTTP 或 HTTPS 端口".into());
        }
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .user_agent("ClipShelf");
        match address.host().ok_or("网页地址没有域名")? {
            url::Host::Ipv4(ip) if public_ip(ip.into()) => {}
            url::Host::Ipv6(ip) if public_ip(ip.into()) => {}
            url::Host::Domain(host) => {
                let addresses: Vec<SocketAddr> =
                    tokio::net::lookup_host((host, port)).await?.collect();
                if addresses.is_empty()
                    || addresses.iter().any(|resolved| {
                        !resolved_address_allowed(&address, resolved.ip(), for_icon)
                    })
                {
                    return Err("不读取内网网页".into());
                }
                builder = builder.resolve_to_addrs(host, &addresses);
            }
            _ => return Err("不读取内网网页".into()),
        }
        let response = builder.build()?.get(address.clone()).send().await?;
        if !response.status().is_redirection() {
            return Ok(response);
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .ok_or("网页跳转没有目标")?
            .to_str()?;
        address = address.join(location)?;
    }
    Err("网页跳转过多".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_icon_domains_accept_proxy_fake_ips() {
        let https = Url::parse("https://example.com/favicon.ico").unwrap();
        let http = Url::parse("http://example.com/favicon.ico").unwrap();
        let alternate_port = Url::parse("https://example.com:8443/favicon.ico").unwrap();
        let literal = Url::parse("https://198.19.23.44/favicon.ico").unwrap();
        let proxy = "198.19.23.44".parse().unwrap();
        assert!(resolved_address_allowed(&https, proxy, true));
        assert!(!resolved_address_allowed(&https, proxy, false));
        assert!(!resolved_address_allowed(&http, proxy, true));
        assert!(!resolved_address_allowed(&alternate_port, proxy, true));
        assert!(!resolved_address_allowed(&literal, proxy, true));
        for address in ["192.168.1.6", "127.0.0.1", "169.254.169.254", "::1"] {
            assert!(!resolved_address_allowed(
                &https,
                address.parse().unwrap(),
                true
            ));
        }
    }

    #[test]
    fn public_fetch_rejects_non_public_targets() {
        for address in [
            "127.0.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "169.254.169.254",
            "224.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "fd00::1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
        ] {
            assert!(!public_ip(address.parse().unwrap()), "{address}");
        }
        assert!(public_ip("8.8.8.8".parse().unwrap()));
        assert!(public_ip("2606:4700:4700::1111".parse().unwrap()));
        tauri::async_runtime::block_on(async {
            let result = fetch(Url::parse("http://127.0.0.1/").unwrap()).await;
            assert_eq!(result.unwrap_err().to_string(), "不读取内网网页");
        });
    }
}
