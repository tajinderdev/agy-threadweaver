import * as vscode from 'vscode';
import * as cp from 'child_process';
import * as path from 'path';
import * as fs from 'fs';
import * as os from 'os';
import * as http from 'http';

export interface DaemonStatus {
  running: boolean;
  pid: number | null;
  port: number;
  token_exists: boolean;
  db_exists: boolean;
  version: string;
}

export interface DaemonHealth {
  status: string;
  service: string;
  version: string;
}

export class DaemonClient implements vscode.Disposable {
  private childProcess: cp.ChildProcess | null = null;
  private port: number = 43110;
  private token: string | null = null;
  private healthInterval: NodeJS.Timeout | null = null;
  private isAlive: boolean = false;
  private readonly onDidChangeStatusEmitter = new vscode.EventEmitter<boolean>();
  public readonly onDidChangeStatus = this.onDidChangeStatusEmitter.event;

  constructor(private readonly context: vscode.ExtensionContext) {
    this.token = this.readAuthToken();
  }

  public get running(): boolean {
    return this.isAlive;
  }

  public get proxyPort(): number {
    return this.port;
  }

  public get authToken(): string | null {
    return this.token;
  }

  /**
   * Discovers the ucm-core executable binary path.
   */
  public resolveBinaryPath(): string | null {
    // 1. Check custom path configured in VS Code settings
    const config = vscode.workspace.getConfiguration('threadweaver');
    const customPath = config.get<string>('ucmDaemonPath');
    if (customPath && fs.existsSync(customPath)) {
      return customPath;
    }

    const isWindows = process.platform === 'win32';
    const binName = isWindows ? 'ucm-core.exe' : 'ucm-core';

    // 2. Check local workspace target/debug or target/release
    const cwdDebug = path.join(process.cwd(), 'target', 'debug', binName);
    if (fs.existsSync(cwdDebug)) {
      return cwdDebug;
    }
    const cwdRelease = path.join(process.cwd(), 'target', 'release', binName);
    if (fs.existsSync(cwdRelease)) {
      return cwdRelease;
    }

    const workspaceFolders = vscode.workspace.workspaceFolders;
    if (workspaceFolders) {
      for (const folder of workspaceFolders) {
        const debugPath = path.join(folder.uri.fsPath, 'target', 'debug', binName);
        if (fs.existsSync(debugPath)) {
          return debugPath;
        }
        const releasePath = path.join(folder.uri.fsPath, 'target', 'release', binName);
        if (fs.existsSync(releasePath)) {
          return releasePath;
        }
      }
    }

    // 3. Check extension bundled binary path
    const bundledPath = this.context.asAbsolutePath(path.join('bin', binName));
    if (fs.existsSync(bundledPath)) {
      return bundledPath;
    }

    // 4. Fallback to Cargo home bin
    const cargoBin = path.join(os.homedir(), '.cargo', 'bin', binName);
    if (fs.existsSync(cargoBin)) {
      return cargoBin;
    }

    return null;
  }

  /**
   * Reads auth token from ~/.ucm/token
   */
  public readAuthToken(): string | null {
    try {
      const tokenPath = path.join(os.homedir(), '.ucm', 'token');
      if (fs.existsSync(tokenPath)) {
        const content = fs.readFileSync(tokenPath, 'utf8').trim();
        if (content.length > 0) {
          this.token = content;
          return content;
        }
      }
    } catch {
      // Ignore read errors
    }
    return null;
  }

  /**
   * Starts the ucm-core daemon if not already running.
   */
  public async start(): Promise<boolean> {
    // Check if daemon is already running via HTTP health ping
    const healthy = await this.pingHealth();
    if (healthy) {
      this.isAlive = true;
      this.readAuthToken();
      this.startHealthPolling();
      this.onDidChangeStatusEmitter.fire(true);
      return true;
    }

    const binPath = this.resolveBinaryPath();
    if (!binPath) {
      console.warn('[DaemonClient] ucm-core binary not found. Daemon auto-spawn skipped.');
      return false;
    }

    console.log(`[DaemonClient] Spawning ucm-core daemon from ${binPath}...`);

    try {
      this.childProcess = cp.spawn(binPath, ['--port', String(this.port), 'start', '--foreground'], {
        detached: false,
        stdio: ['ignore', 'pipe', 'pipe'],
      });

      this.childProcess.stdout?.on('data', (data) => {
        const text = data.toString().trim();
        if (text) {
          console.log(`[ucm-core stdout] ${text}`);
        }
      });

      this.childProcess.stderr?.on('data', (data) => {
        const text = data.toString().trim();
        if (text) {
          console.error(`[ucm-core stderr] ${text}`);
        }
      });

      this.childProcess.on('exit', (code, signal) => {
        console.log(`[DaemonClient] ucm-core process exited with code ${code}, signal ${signal}`);
        this.childProcess = null;
        this.setAlive(false);
      });

      // Wait for health endpoint to report ready
      for (let i = 0; i < 20; i++) {
        await new Promise((resolve) => setTimeout(resolve, 250));
        if (await this.pingHealth()) {
          this.setAlive(true);
          this.readAuthToken();
          this.startHealthPolling();
          return true;
        }
      }
    } catch (err) {
      console.error('[DaemonClient] Failed to start ucm-core process:', err);
    }

    return false;
  }

  /**
   * Stops the running daemon.
   */
  public async stop(): Promise<void> {
    this.stopHealthPolling();

    if (this.childProcess && !this.childProcess.killed) {
      this.childProcess.kill();
      this.childProcess = null;
    }

    // Also attempt CLI stop command
    const binPath = this.resolveBinaryPath();
    if (binPath) {
      try {
        cp.spawnSync(binPath, ['stop']);
      } catch {
        // Ignore
      }
    }

    this.setAlive(false);
  }

  /**
   * Pings HTTP /health endpoint on 127.0.0.1:<port>
   */
  public async pingHealth(): Promise<boolean> {
    try {
      const res = await this.httpGet<DaemonHealth>('/health');
      return res?.status === 'healthy';
    } catch {
      return false;
    }
  }

  /**
   * Retrieves daemon status from /status
   */
  public async getStatus(): Promise<DaemonStatus | null> {
    try {
      return await this.httpGet<DaemonStatus>('/status');
    } catch {
      return null;
    }
  }

  private startHealthPolling() {
    if (this.healthInterval) {
      clearInterval(this.healthInterval);
    }
    this.healthInterval = setInterval(async () => {
      const alive = await this.pingHealth();
      this.setAlive(alive);
    }, 5000);
  }

  private stopHealthPolling() {
    if (this.healthInterval) {
      clearInterval(this.healthInterval);
      this.healthInterval = null;
    }
  }

  private setAlive(val: boolean) {
    if (this.isAlive !== val) {
      this.isAlive = val;
      this.onDidChangeStatusEmitter.fire(val);
    }
  }

  public httpGet<T>(pathUrl: string): Promise<T> {
    return this.httpRequest<T>('GET', pathUrl);
  }

  public httpPost<T>(pathUrl: string, body?: any): Promise<T> {
    return this.httpRequest<T>('POST', pathUrl, body);
  }

  public async maskNode(nodeId: string, masked: boolean): Promise<any> {
    return this.httpPost('/v1/surgery/mask', { node_id: nodeId, masked });
  }

  public async editNodePrompt(nodeId: string, text: string): Promise<any> {
    return this.httpPost('/v1/surgery/edit', { node_id: nodeId, text });
  }

  public async rewindSession(sessionId: string, nodeId: string): Promise<any> {
    return this.httpPost('/v1/surgery/rewind', { session_id: sessionId, node_id: nodeId });
  }

  public async getSessionTrail(sessionId: string): Promise<any> {
    return this.httpGet(`/v1/sessions/${encodeURIComponent(sessionId)}/trail`);
  }

  public async getSessionNodes(sessionId: string): Promise<any> {
    return this.httpGet(`/v1/sessions/${encodeURIComponent(sessionId)}/nodes`);
  }

  public async getTelemetry(sessionId?: string): Promise<any> {
    const p = sessionId ? `/v1/telemetry/${encodeURIComponent(sessionId)}` : '/v1/telemetry';
    return this.httpGet(p);
  }

  private httpRequest<T>(method: 'GET' | 'POST', pathUrl: string, body?: any): Promise<T> {
    return new Promise((resolve, reject) => {
      const payloadStr = body ? JSON.stringify(body) : undefined;
      const options: http.RequestOptions = {
        hostname: '127.0.0.1',
        port: this.port,
        path: pathUrl,
        method: method,
        timeout: 4000,
        headers: {
          'Accept': 'application/json',
          ...(payloadStr ? { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(payloadStr) } : {}),
          ...(this.token ? { 'Authorization': `Bearer ${this.token}` } : {}),
        },
      };

      const req = http.request(options, (res) => {
        let data = '';
        res.on('data', (chunk) => {
          data += chunk;
        });
        res.on('end', () => {
          if (res.statusCode && res.statusCode >= 200 && res.statusCode < 300) {
            try {
              resolve(JSON.parse(data) as T);
            } catch (e) {
              reject(e);
            }
          } else {
            reject(new Error(`HTTP ${res.statusCode}: ${data}`));
          }
        });
      });

      req.on('error', (err) => {
        reject(err);
      });

      req.on('timeout', () => {
        req.destroy();
        reject(new Error('HTTP request timed out'));
      });

      if (payloadStr) {
        req.write(payloadStr);
      }
      req.end();
    });
  }

  public dispose() {
    this.stopHealthPolling();
    if (this.childProcess && !this.childProcess.killed) {
      this.childProcess.kill();
    }
    this.onDidChangeStatusEmitter.dispose();
  }
}
