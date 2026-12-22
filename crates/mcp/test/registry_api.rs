//! Pure registry parsing + classification tests: offline fixtures only, no
//! network. Wired into `crates/mcp/src/lib.rs` as `registry_api_tests`.

use super::*;

#[test]
fn parse_list_filters_inactive_entries() {
    let servers = parse_list(list_fixture()).unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "io.github.User/mcp-filesystem");
    assert_eq!(servers[0].title, "Filesystem");
    assert_eq!(servers[0].description, "Local file access");
    assert_eq!(servers[0].version, "1.0.0");
    assert_eq!(
        servers[0].website_url.as_deref(),
        Some("https://example.com")
    );
    assert_eq!(
        servers[0].repository_url.as_deref(),
        Some("https://github.com/user/mcp-filesystem")
    );
    assert_eq!(servers[0].packages.len(), 1);
    assert_eq!(servers[0].remotes.len(), 0);

    let pkg = &servers[0].packages[0];
    assert_eq!(pkg.registry_type, "npm");
    assert_eq!(pkg.identifier, "@modelcontextprotocol/server-filesystem");
    assert_eq!(pkg.version.as_deref(), Some("1.0.0"));
    assert_eq!(pkg.runtime_hint.as_deref(), Some("npx"));
    assert_eq!(pkg.transport_type.as_deref(), Some("stdio"));
    assert_eq!(pkg.runtime_arguments, Vec::<String>::new());
    assert_eq!(pkg.package_arguments, Vec::<String>::new());
    assert_eq!(pkg.environment_variables.len(), 0);
}

#[test]
fn parse_list_accepts_the_servers_envelope_the_live_registry_returns() {
    // The endpoint answers `{"metadata": …, "servers": […]}`; a bare-array-only
    // parser made `/mcp search` fail against the real registry (found by running
    // it against registry.modelcontextprotocol.io, not by reading the fixture).
    let array = list_fixture();
    let wrapped =
        format!("{{\"metadata\":{{\"count\":2,\"nextCursor\":\"abc\"}},\"servers\":{array}}}");
    let servers = parse_list(&wrapped).unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "io.github.User/mcp-filesystem");
}

#[test]
fn parse_list_error_names_the_shape_without_pasting_the_body() {
    let big = format!("{{\"unexpected\": \"{}\"}}", "x".repeat(4000));
    let error = parse_list(&big).unwrap_err();
    assert!(error.contains("no 'servers' array"), "{error}");
    assert!(!error.contains("xxxx"), "the body leaked into the error");
}

#[test]
fn parse_detail_round_trips_one_server() {
    let detail = r#"{
  "server": {
    "name": "io.github.User/mcp-filesystem",
    "title": "Filesystem",
    "description": "Local file access",
    "version": "1.0.0",
    "packages": [
      {
        "registryType": "npm",
        "identifier": "@modelcontextprotocol/server-filesystem",
        "version": "1.0.0",
        "runtimeHint": null,
        "transport": {"type": "stdio"},
        "runtimeArguments": ["--arg"],
        "packageArguments": ["--pkg-arg"],
        "environmentVariables": [
          {"name": "ROOT", "description": "root path", "isRequired": true, "isSecret": false, "default": "/tmp", "format": "filepath"},
          {"name": "SECRET", "description": "a secret", "isRequired": true, "isSecret": true, "default": null, "format": "string"}
        ]
      }
    ],
    "remotes": []
  }
}"#;
    let server = parse_detail(detail).unwrap();
    assert_eq!(server.name, "io.github.User/mcp-filesystem");
    assert_eq!(server.title, "Filesystem");
    assert_eq!(server.packages.len(), 1);
    let pkg = &server.packages[0];
    assert_eq!(pkg.runtime_arguments, vec!["--arg".to_string()]);
    assert_eq!(pkg.package_arguments, vec!["--pkg-arg".to_string()]);
    assert_eq!(pkg.environment_variables.len(), 2);
    let root = &pkg.environment_variables[0];
    assert_eq!(root.name, "ROOT");
    assert!(root.is_required);
    assert!(!root.is_secret);
    assert_eq!(root.default.as_deref(), Some("/tmp"));
    assert_eq!(root.format, "filepath");
    let secret = &pkg.environment_variables[1];
    assert_eq!(secret.name, "SECRET");
    assert!(secret.is_required);
    assert!(secret.is_secret);
    assert_eq!(secret.default, None);
}

#[test]
fn parse_detail_missing_server_field_is_an_error() {
    let error = parse_detail(r#"{}"#).unwrap_err();
    assert!(error.contains("no 'server' field"));
}

#[test]
fn classify_installable_when_stdio_package_exists() {
    let server = stdio_server();
    assert_eq!(classify(&server), Class::Installable);
}

#[test]
fn classify_refused_remote_only_when_no_stdio() {
    let server = RegistryServer {
        name: "x".to_string(),
        title: String::new(),
        description: String::new(),
        version: String::new(),
        website_url: None,
        repository_url: None,
        packages: vec![],
        remotes: vec![Remote {
            r#type: "streamable-http".to_string(),
            url: "https://example.com/mcp".to_string(),
            headers: vec![],
        }],
    };
    assert_eq!(classify(&server), Class::RefusedRemoteOnly);
}

#[test]
fn classify_refused_oauth_lists_required_env_names() {
    let mut server = stdio_server();
    server.packages[0].environment_variables = vec![
        EnvVar {
            name: "OAUTH_CLIENT_ID".to_string(),
            description: "client id".to_string(),
            is_required: true,
            is_secret: true,
            default: None,
            format: "string".to_string(),
        },
        EnvVar {
            name: "NORMAL".to_string(),
            description: "just a normal var".to_string(),
            is_required: true,
            is_secret: false,
            default: None,
            format: "string".to_string(),
        },
    ];
    let class = classify(&server);
    match class {
        Class::RefusedOAuth { required_env } => {
            assert_eq!(required_env, vec!["OAUTH_CLIENT_ID".to_string()]);
        }
        other => panic!("expected RefusedOAuth, got {other:?}"),
    }
}

#[test]
fn classify_refused_oauth_from_description_keywords() {
    let mut server = stdio_server();
    server.packages[0].environment_variables = vec![EnvVar {
        name: "REFRESH_TOKEN".to_string(),
        description: "complete the browser redirect consent flow".to_string(),
        is_required: true,
        is_secret: true,
        default: None,
        format: "string".to_string(),
    }];
    let class = classify(&server);
    match class {
        Class::RefusedOAuth { required_env } => {
            assert_eq!(required_env, vec!["REFRESH_TOKEN".to_string()]);
        }
        other => panic!("expected RefusedOAuth, got {other:?}"),
    }
}

#[test]
fn local_name_preserves_dashes_and_lowercases() {
    assert_eq!(
        local_name("io.github.Digital-Confirmed/mcp-filesystem", &[]),
        "mcp-filesystem"
    );
}

#[test]
fn local_name_replaces_invalid_chars() {
    assert_eq!(local_name("io.github.User/My.Server!", &[]), "my.server_");
}

#[test]
fn local_name_truncates_to_64() {
    let long = "x".repeat(100);
    let name = local_name(&format!("io.github.User/{long}"), &[]);
    assert_eq!(name.len(), 64);
    assert_eq!(name, "x".repeat(64));
}

#[test]
fn local_name_collisions_get_suffixes() {
    let existing = vec!["mcp-fs".to_string()];
    assert_eq!(local_name("io.github.User/mcp-fs", &existing), "mcp-fs-2");
    let existing = vec!["mcp-fs".to_string(), "mcp-fs-2".to_string()];
    assert_eq!(local_name("io.github.User/mcp-fs", &existing), "mcp-fs-3");
}

#[test]
fn local_name_collision_stays_within_64() {
    let base = "x".repeat(64);
    let existing = vec![base.clone()];
    let name = local_name(&format!("io.github.User/{base}"), &existing);
    assert!(name.len() <= 64);
    assert_ne!(name, base);
}

#[test]
fn local_name_result_satisfies_the_stem_rule() {
    let cases = [
        "io.github.User/mcp-filesystem",
        "io.github.User/My.Server!",
        "io.github.User/ALL_CAPS",
        "io.github.User/dash-and_under.score",
        "no-slash-at-all",
        "/leading-slash",
    ];
    for registry_name in cases {
        let name = local_name(registry_name, &[]);
        assert!(
            validate_server_name(&name).is_ok(),
            "'{name}' from '{registry_name}'"
        );
    }
}

fn stdio_server() -> RegistryServer {
    RegistryServer {
        name: "x".to_string(),
        title: String::new(),
        description: String::new(),
        version: String::new(),
        website_url: None,
        repository_url: None,
        packages: vec![Package {
            registry_type: "npm".to_string(),
            identifier: "pkg".to_string(),
            version: None,
            runtime_hint: None,
            transport_type: Some("stdio".to_string()),
            runtime_arguments: vec![],
            package_arguments: vec![],
            environment_variables: vec![],
        }],
        remotes: vec![],
    }
}

fn list_fixture() -> &'static str {
    r#"[
  {
    "server": {
      "name": "io.github.User/mcp-filesystem",
      "title": "Filesystem",
      "description": "Local file access",
      "version": "1.0.0",
      "websiteUrl": "https://example.com",
      "repository": {"url": "https://github.com/user/mcp-filesystem"},
      "packages": [
        {
          "registryType": "npm",
          "identifier": "@modelcontextprotocol/server-filesystem",
          "version": "1.0.0",
          "runtimeHint": "npx",
          "transport": {"type": "stdio"},
          "runtimeArguments": [],
          "packageArguments": [],
          "environmentVariables": []
        }
      ],
      "remotes": []
    },
    "_meta": {"io.modelcontextprotocol.registry/official": {"status": "active", "isLatest": true}}
  },
  {
    "server": {
      "name": "io.github.User/old-server",
      "title": "Old",
      "description": "Deprecated",
      "version": "0.1.0",
      "packages": [],
      "remotes": [{"type": "streamable-http", "url": "https://example.com/mcp"}]
    },
    "_meta": {"io.modelcontextprotocol.registry/official": {"status": "deprecated", "isLatest": true}}
  }
]"#
}
