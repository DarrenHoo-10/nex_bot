export interface SessionFetchInit extends RequestInit {
  bypassCustomProtocolHandlers?: boolean;
}

export interface LocalUiSessionLike {
  fetch(input: string | Request, init?: SessionFetchInit): Promise<Response>;
  protocol: {
    handle(scheme: string, handler: (request: Request) => Response | Promise<Response>): void;
  };
}

export function cancelCliRequest(id: string, origin: string): void;

export function forwardSessionRequest(
  session: Pick<LocalUiSessionLike, "fetch">,
  request: Request,
  getOrigin?: () => string | undefined,
): Promise<Response>;

export function installLocalUi(
  session: LocalUiSessionLike,
  directory: string,
  getOrigin: () => string | undefined,
  onExtraRequest?: (request: Request) => Response | Promise<Response> | null | undefined,
): boolean;
