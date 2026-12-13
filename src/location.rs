//! The computer's own location (Core Location on macOS), for the map's
//! "Show my location" button: a position plus its accuracy radius.

/// What the location service has for us right now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fix {
    /// Allowed; no position yet.
    Waiting,
    /// The user hasn't answered the permission question (or macOS never
    /// showed it: it doesn't for programs started from a terminal).
    Asking,
    /// Location access was refused for Brisk (System Settings › Privacy).
    Denied,
    /// Location Services are off, or not available on this system.
    Unavailable,
    /// A position, with the radius (metres) it is good to.
    At { lon: f64, lat: f64, accuracy: f64 },
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Fix;
    use objc2::rc::Retained;
    use objc2_core_location::{CLAuthorizationStatus, CLLocationManager};

    /// Location updates, running while this is alive.
    pub struct Locator {
        mgr: Retained<CLLocationManager>,
    }

    impl Locator {
        /// Starts updates (and asks the user the first time). Must be
        /// called on the main thread: updates come through its run loop.
        pub fn start() -> Self {
            // SAFETY: plain Core Location calls on the main thread.
            unsafe {
                let mgr = CLLocationManager::new();
                mgr.setDesiredAccuracy(objc2_core_location::kCLLocationAccuracyBest);
                mgr.requestWhenInUseAuthorization();
                mgr.startUpdatingLocation();
                Self { mgr }
            }
        }

        pub fn fix(&self) -> Fix {
            // SAFETY: as above; `location` is a cached property read.
            unsafe {
                if !CLLocationManager::locationServicesEnabled_class() {
                    return Fix::Unavailable;
                }
                let s = self.mgr.authorizationStatus();
                if s == CLAuthorizationStatus::kCLAuthorizationStatusDenied
                    || s == CLAuthorizationStatus::kCLAuthorizationStatusRestricted
                {
                    return Fix::Denied;
                }
                if s == CLAuthorizationStatus::kCLAuthorizationStatusNotDetermined {
                    return Fix::Asking;
                }
                match self.mgr.location() {
                    Some(l) if l.horizontalAccuracy() >= 0.0 => {
                        let c = l.coordinate();
                        Fix::At { lon: c.longitude, lat: c.latitude, accuracy: l.horizontalAccuracy() }
                    }
                    _ => Fix::Waiting,
                }
            }
        }
    }

    impl Drop for Locator {
        fn drop(&mut self) {
            // SAFETY: stops the updates `start` began.
            unsafe { self.mgr.stopUpdatingLocation() }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Fix;

    pub struct Locator;

    impl Locator {
        pub fn start() -> Self {
            Locator
        }
        pub fn fix(&self) -> Fix {
            Fix::Unavailable
        }
    }
}

pub use imp::Locator;

/// Running as Brisk.app (not the bare binary)? macOS only asks for
/// location on behalf of an app bundle that says why it wants it.
pub fn in_app_bundle() -> bool {
    std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// The zoom that fits an accuracy circle of `accuracy` metres at `lat`
/// into a view `view_pts` points across, kept between z15 and z19 (an editor
/// zooms in close on a good fix, out on a rough one).
pub fn zoom_for(accuracy: f64, lat: f64, view_pts: f64) -> f64 {
    let ground_per_pt_wanted = (accuracy.max(10.0) * 2.0 * 1.6) / view_pts.max(100.0);
    // At zoom z, ground metres per point = 40075016.686 * cos(lat) / (256 * 2^z).
    let z = (crate::geo::WORLD * crate::geo::ground_factor(lat) / (256.0 * ground_per_pt_wanted)).log2();
    z.clamp(15.0, 19.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rough_fixes_zoom_out_and_good_ones_zoom_in() {
        let good = zoom_for(10.0, 52.65, 1000.0);
        let rough = zoom_for(800.0, 52.65, 1000.0);
        assert!(good > rough);
        assert!((15.0..=19.0).contains(&good) && (15.0..=19.0).contains(&rough));
        assert_eq!(zoom_for(5000.0, 52.65, 1000.0), 15.0);
        assert_eq!(zoom_for(1.0, 52.65, 1000.0), 19.0);
    }
}
