package com.enoch.arbitrator

/** The circle around home that the server gave this phone to watch. */
data class HomeCircle(val lat: Double, val lon: Double, val radiusM: Double)

/** How someone came home: [by] "driving", "biking", "walking", or null when not sure. [ownCar] is null without a picked car. */
data class Arrival(val by: String?, val ownCar: Boolean?)

/**
 * How this phone has been travelling since it left home. Times are since the
 * phone started; 0 means "still going on".
 *
 * Someone who gets out of a car is walking by the time the arrival is
 * noticed, so a ride counts for [JUST_NOW_MS] after it ended.
 */
data class Trip(
    val ride: String? = null,
    val rideEnded: Long = 0,
    val walking: Boolean = false,
    val carConnected: Boolean = false,
    /** null: not connected since the phone started. */
    val carLeft: Long? = null,
) {
    fun started(activity: String, at: Long): Trip = when {
        activity != WALKING -> copy(ride = activity, rideEnded = 0, walking = false)
        ride != null && rideEnded == 0L -> copy(rideEnded = at, walking = true)
        else -> copy(walking = true)
    }

    fun ended(activity: String, at: Long): Trip = when {
        activity == WALKING -> copy(walking = false)
        activity == ride && rideEnded == 0L -> copy(rideEnded = at)
        else -> this
    }

    fun car(connected: Boolean, at: Long): Trip = copy(carConnected = connected, carLeft = if (connected) carLeft else at)

    /** Clear travel-mode state at trip boundaries while keeping car connection info. */
    fun clearTravel(): Trip = copy(ride = null, rideEnded = 0, walking = false)

    fun arrival(now: Long, carPicked: Boolean): Arrival {
        val ownCar = carPicked && (carConnected || carLeft?.let { justNow(it, now) } == true)
        val by = when {
            ownCar -> DRIVING
            ride != null && (rideEnded == 0L || justNow(rideEnded, now)) -> ride
            walking -> WALKING
            else -> null
        }
        return Arrival(by, if (carPicked) ownCar else null)
    }

    /** One line for the phone's own storage, as Android may stop the app halfway. */
    fun save(boot: Int): String = listOf(boot, ride ?: "", rideEnded, walking, carConnected, carLeft ?: "").joinToString(";")

    companion object {
        /** What [save] wrote, or nothing known when the phone was restarted since: its clock began again. */
        fun load(text: String?, boot: Int): Trip {
            val p = text?.split(";") ?: return Trip()
            if (p.size != 6 || p[0].toIntOrNull() != boot) return Trip()
            return Trip(p[1].ifEmpty { null }, p[2].toLongOrNull() ?: return Trip(), p[3] == "true", p[4] == "true", p[5].toLongOrNull())
        }

        const val DRIVING = "driving"
        const val BIKING = "biking"
        const val WALKING = "walking"
        const val JUST_NOW_MS = 3 * 60_000L

        fun justNow(then: Long, now: Long) = now - then in 0..JUST_NOW_MS
    }
}
