package com.amurcanov.tgwsproxy.ui

import com.amurcanov.tgwsproxy.ProxyConnectionState
import com.amurcanov.tgwsproxy.R
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Test

class ConnectionLabelTest {
    @Test
    fun localListenerDoesNotClaimATelegramConnection() {
        assertEquals(R.string.notification_waiting_telegram, connectionLabel(ProxyConnectionState.LISTENING))
        assertEquals(R.string.status_upstream_connecting, connectionLabel(ProxyConnectionState.CONNECTING))
        assertEquals(R.string.status_upstream_verified, connectionLabel(ProxyConnectionState.UPSTREAM_VERIFIED))
        assertEquals(R.string.status_user_connected, connectionLabel(ProxyConnectionState.RELAYING_BYTES))
        assertEquals(R.string.status_degraded, connectionLabel(ProxyConnectionState.DEGRADED))
        assertEquals(R.string.status_user_disconnected, connectionLabel(ProxyConnectionState.STOPPED))
    }

    @Test
    fun websocketFamilyAndPortAloneCannotEstablishTls() {
        val cf = JSONObject().put("kind", "CfWss")
        assertEquals(R.string.route_transport_unknown, routeLabel(cf))
        assertEquals(R.string.route_cf_ws, routeLabel(cf.put("secure", false)))
        assertEquals(R.string.route_cf_wss, routeLabel(cf.put("secure", true)))
        val worker = JSONObject().put("kind", "WorkerWss")
        assertEquals(R.string.route_worker_ws, routeLabel(worker.put("secure", false)))
        assertEquals(R.string.route_worker_wss, routeLabel(worker.put("secure", true)))
        assertEquals(R.string.route_mtproto_tcp, routeLabel(JSONObject().put("kind", "Tcp").put("port", 443)))
    }

    @Test
    fun mediaLabelRequiresConsistentTransportAndSecurityEvidence() {
        val media = JSONObject().put("transport", "CfH2Media")
        assertEquals(R.string.route_transport_unknown, mediaRouteLabel(media))
        assertEquals(R.string.route_transport_unknown, mediaRouteLabel(media.put("secure", false)))
        assertEquals(R.string.route_h2_media, mediaRouteLabel(media.put("secure", true)))
        assertEquals(R.string.route_transport_unknown, mediaRouteLabel(media.put("transport", "CfWs80")))
        assertEquals(R.string.route_cf_ws, mediaRouteLabel(media.put("secure", false)))
        assertEquals(R.string.route_mtproto_tcp, mediaRouteLabel(media.put("transport", "TcpFallback")))
    }
}
