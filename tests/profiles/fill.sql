-- The profile of a release (tests/profiles.rs): presets/client.sql, every
-- plugin on, and a row in each list it lacks. Grow it with the plugins.

INSERT INTO kernel_settings (id, json) VALUES
  ('vless-inbound.settings', json_object(
    'domain', 'vpn.example.com', 'port', 8443, 'redirect_http', json('false')));

INSERT INTO subscriptions (id, url, skipped) VALUES
  ('5d0b9c42-5b8e-4c3f-9a51-0c6f2e1d7a10', 'https://subscription.example.invalid/homeport', 0);

INSERT INTO servers (id, source, name, protocol, address, port, options) VALUES
  (new_id(), '5d0b9c42-5b8e-4c3f-9a51-0c6f2e1d7a10', 'Example', 'Vless', 'vless.example.invalid', 443,
   json_object('uuid', '2f6a8b1e-4f53-4d0e-9c7a-3b1d5e8f9a20', 'tls', json('true')));

INSERT INTO chain_exit_servers (id, name, link, protocol, server, port, options) VALUES
  (new_id(), 'Exit', 'socks5://exit.example.invalid:1080', 'Socks5', 'exit.example.invalid', 1080, json_object());

INSERT INTO dns_hosts (id, domain, ip) VALUES
  (new_id(), 'nas.home', '192.168.1.10');

INSERT INTO vless_inbound_clients (id, name) VALUES
  ('8c1f4e2a-7b3d-4a6e-b5c9-1d2e3f4a5b60', 'Phone');

INSERT INTO install_to_server_servers
  (id, name, host, ssh_port, ssh_login, system, sudo_password, panel, login, password, directory, ready) VALUES
  (new_id(), 'Frankfurt', 'vps.example.invalid', 22, 'root', 'Ubuntu 24.04 LTS on x86_64', 0,
   'https://panel.example.invalid', 'admin', 'secret', '/opt/homeport', 1);
