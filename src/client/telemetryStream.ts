import * as http from 'http';
import * as vscode from 'vscode';
import { DaemonClient } from './daemonClient';

export interface SessionTelemetryUpdate {
  sessionId: string;
  title?: string;
  activeHead?: string;
  telemetry?: {
    active_window_tokens: number;
    cumulative_input_tokens: number;
    cumulative_output_tokens: number;
    cache_creation_tokens: number;
    cache_read_tokens: number;
    estimated_cost_usd: number;
    health_status: 'LIGHT' | 'MODERATE' | 'HEAVY';
  };
}

export interface TelemetryPayload {
  timestamp: number;
  sessions: Array<{
    session_id: string;
    title?: string;
    active_head?: string;
    telemetry?: any;
  }>;
}

export class TelemetryStreamClient implements vscode.Disposable {
  private activeReq: http.ClientRequest | null = null;
  private isConnected: boolean = false;
  private reconnectTimeout: NodeJS.Timeout | null = null;
  private readonly onDidReceiveTelemetryEmitter = new vscode.EventEmitter<TelemetryPayload>();
  public readonly onDidReceiveTelemetry = this.onDidReceiveTelemetryEmitter.event;

  constructor(private readonly daemonClient: DaemonClient) {
    this.daemonClient.onDidChangeStatus((running) => {
      if (running) {
        this.start();
      } else {
        this.stop();
      }
    });
  }

  public get connected(): boolean {
    return this.isConnected;
  }

  public start() {
    if (this.activeReq || !this.daemonClient.running) {
      return;
    }

    try {
      const options: http.RequestOptions = {
        hostname: '127.0.0.1',
        port: this.daemonClient.proxyPort,
        path: '/v1/telemetry/sse',
        method: 'GET',
        headers: {
          'Accept': 'text/event-stream',
          'Cache-Control': 'no-cache',
          ...(this.daemonClient.authToken
            ? { 'Authorization': `Bearer ${this.daemonClient.authToken}` }
            : {}),
        },
      };

      const req = http.request(options, (res) => {
        if (res.statusCode !== 200) {
          this.scheduleReconnect();
          return;
        }

        this.isConnected = true;
        let buffer = '';

        res.on('data', (chunk: Buffer) => {
          buffer += chunk.toString('utf8');
          const lines = buffer.split('\n');
          // Retain last partial line
          buffer = lines.pop() || '';

          for (const line of lines) {
            const trimmed = line.trim();
            if (trimmed.startsWith('data:')) {
              const jsonStr = trimmed.slice(5).trim();
              if (jsonStr) {
                try {
                  const data: TelemetryPayload = JSON.parse(jsonStr);
                  this.onDidReceiveTelemetryEmitter.fire(data);
                } catch {
                  // Ignore JSON parse error on malformed chunks
                }
              }
            }
          }
        });

        res.on('end', () => {
          this.isConnected = false;
          this.scheduleReconnect();
        });

        res.on('error', () => {
          this.isConnected = false;
          this.scheduleReconnect();
        });
      });

      req.on('error', () => {
        this.isConnected = false;
        this.scheduleReconnect();
      });

      this.activeReq = req;
      req.end();
    } catch {
      this.scheduleReconnect();
    }
  }

  public stop() {
    if (this.reconnectTimeout) {
      clearTimeout(this.reconnectTimeout);
      this.reconnectTimeout = null;
    }
    if (this.activeReq) {
      this.activeReq.destroy();
      this.activeReq = null;
    }
    this.isConnected = false;
  }

  private scheduleReconnect() {
    this.activeReq = null;
    this.isConnected = false;
    if (this.reconnectTimeout) {
      clearTimeout(this.reconnectTimeout);
    }
    if (this.daemonClient.running) {
      this.reconnectTimeout = setTimeout(() => {
        this.start();
      }, 5000);
    }
  }

  public dispose() {
    this.stop();
    this.onDidReceiveTelemetryEmitter.dispose();
  }
}
