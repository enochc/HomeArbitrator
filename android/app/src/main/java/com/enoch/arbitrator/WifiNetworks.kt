package com.enoch.arbitrator

/**
 * The Wi-Fi networks the phone is on, only from what Android's network callback
 * says about each one.
 *
 * Asking Android for the active network when one is lost can still return the
 * lost one. Nothing corrects that later, so the phone then counted as home for
 * a whole trip. A network's name also stays with that network: Android hides it
 * in some callbacks, and a name remembered from home must not pass for the name
 * of the next Wi-Fi.
 *
 * [N] is Android's Network, or anything else in a test. Main thread only.
 */
class WifiNetworks<N> {
    /** Each network and its name, null while Android hasn't told it. Newest last. */
    private val networks = LinkedHashMap<N, String?>()
    private var guessed: N? = null

    val connected: Boolean get() = networks.isNotEmpty()

    /** The name of the newest network that has one. */
    fun ssid(): String? = networks.values.lastOrNull { it != null }

    /** A new callback is about to be registered and will name every network again. */
    fun restart() {
        networks.clear()
        guessed = null
    }

    /** Probably on [network], until the callback says so or [dropGuess]. */
    fun guess(network: N, ssid: String?) {
        networks[network] = ssid
        guessed = network
    }

    fun seen(network: N, ssid: String?) {
        if (network == guessed) guessed = null
        networks[network] = ssid ?: networks[network]
    }

    fun lost(network: N) {
        if (network == guessed) guessed = null
        networks.remove(network)
    }

    /** Forget a guess the callback never confirmed. True if there was one. */
    fun dropGuess(): Boolean {
        val network = guessed ?: return false
        lost(network)
        return true
    }
}
