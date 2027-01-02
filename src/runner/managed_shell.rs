use effigy_containers::EffectiveContainerPolicy;

pub(crate) fn managed_readiness_probe_urls(
    policy: Option<&EffectiveContainerPolicy>,
) -> Vec<String> {
    let Some(policy) = policy else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    policy
        .dns_routes
        .iter()
        .filter(|route| route.target_host.is_none())
        .filter_map(|route| {
            let domain = route.domain.trim();
            if domain.is_empty() {
                return None;
            }
            let scheme = if route.tls { "https" } else { "http" };
            let url = format!("{scheme}://{domain}");
            seen.insert(url.clone()).then_some(url)
        })
        .collect()
}
