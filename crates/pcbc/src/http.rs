/// Build a blocking HTTP client with `aws-lc-rs` installed as the default `rustls` crypto
/// provider, so connections offer the post-quantum X25519MLKEM768 key exchange first.
pub fn http_client_builder() -> reqwest::blocking::ClientBuilder {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::blocking::Client::builder()
}

#[cfg(test)]
mod tests {
    #[test]
    fn http_client_prefers_post_quantum_key_exchange() {
        let _ = super::http_client_builder();
        let provider = rustls::crypto::CryptoProvider::get_default().unwrap();
        assert_eq!(
            provider.kx_groups[0].name(),
            rustls::NamedGroup::X25519MLKEM768
        );
    }
}
