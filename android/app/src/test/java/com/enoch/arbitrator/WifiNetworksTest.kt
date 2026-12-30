package com.enoch.arbitrator

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class WifiNetworksTest {
    private val wifi = WifiNetworks<Int>()

    @Test
    fun losingTheOnlyNetworkIsLeavingWifi() {
        wifi.guess(1, "home")
        wifi.seen(1, "home")
        wifi.lost(1)
        assertFalse(wifi.connected)
        assertNull(wifi.ssid())
    }

    @Test
    fun aMeshHandoffStaysOnWifi() {
        wifi.seen(1, "home")
        wifi.seen(2, "home")
        wifi.lost(1)
        assertTrue(wifi.connected)
        assertEquals("home", wifi.ssid())
    }

    @Test
    fun aHiddenNameKeepsTheOneThatNetworkHad() {
        wifi.seen(1, "home")
        wifi.seen(1, null)
        assertEquals("home", wifi.ssid())
    }

    @Test
    fun theNextNetworkDoesNotInheritTheNameOfHome() {
        wifi.seen(1, "home")
        wifi.lost(1)
        wifi.seen(2, null)
        assertTrue(wifi.connected)
        assertNull(wifi.ssid())
    }

    @Test
    fun aGuessNobodyConfirmsIsDropped() {
        wifi.guess(1, "home")
        assertTrue(wifi.connected)
        assertTrue(wifi.dropGuess())
        assertFalse(wifi.connected)
    }

    @Test
    fun aConfirmedGuessStays() {
        wifi.guess(1, null)
        wifi.seen(1, "home")
        assertFalse(wifi.dropGuess())
        assertEquals("home", wifi.ssid())
    }
}
