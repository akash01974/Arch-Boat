"""Loopback relay for older images that predate the socat dependency."""
import select
import socket
import socketserver


class Relay(socketserver.BaseRequestHandler):
    def handle(self):
        with socket.socket(socket.AF_UNIX) as upstream:
            upstream.connect("/tmp/runtime/proxy/egress.sock")
            peers = {self.request: upstream, upstream: self.request}
            while peers:
                for src in select.select(list(peers), [], [])[0]:
                    data = src.recv(65536)
                    if data:
                        peers[src].sendall(data)
                    else:
                        peers.pop(src).shutdown(socket.SHUT_WR)


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True


with Server(("127.0.0.1", 8118), Relay) as server:
    server.serve_forever()
