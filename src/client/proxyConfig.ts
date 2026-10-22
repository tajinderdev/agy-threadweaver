import * as vscode from 'vscode';
import { DaemonClient } from './daemonClient';

export class ProxyConfigManager {
  constructor(
    private readonly context: vscode.ExtensionContext,
    private readonly daemonClient: DaemonClient
  ) {}

  /**
   * Injects loopback proxy environment variables into the extension's terminal collection.
   */
  public applyTerminalProxyEnvironment() {
    const envCollection = this.context.environmentVariableCollection;
    const port = this.daemonClient.proxyPort;
    const token = this.daemonClient.authToken;

    const anthropicProxyUrl = `http://127.0.0.1:${port}/v1/anthropic`;
    const openaiProxyUrl = `http://127.0.0.1:${port}/v1`;

    envCollection.replace('ANTHROPIC_BASE_URL', anthropicProxyUrl);
    envCollection.replace('OPENAI_BASE_URL', openaiProxyUrl);
    envCollection.replace('UCM_PROXY_PORT', String(port));

    if (token) {
      envCollection.replace('UCM_TOKEN', token);
    }

    envCollection.description = 'UCM Loopback Proxy active on port ' + port;
    console.log(`[ProxyConfig] Injected terminal environment: ANTHROPIC_BASE_URL=${anthropicProxyUrl}`);
  }

  /**
   * Clears terminal environment variable overrides.
   */
  public clearTerminalProxyEnvironment() {
    const envCollection = this.context.environmentVariableCollection;
    envCollection.clear();
    console.log('[ProxyConfig] Cleared terminal proxy environment.');
  }
}
