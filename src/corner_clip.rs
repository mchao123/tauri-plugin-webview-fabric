use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::Entry},
};
use tauri::webview::PlatformWebview;
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, POINT, RECT},
        Graphics::{
            DirectComposition::{
                DCOMPOSITION_BORDER_MODE_SOFT, DCompositionCreateDevice, IDCompositionDevice,
                IDCompositionRectangleClip, IDCompositionTarget, IDCompositionVisual,
            },
            Dxgi::IDXGIDevice,
            Gdi::MapWindowPoints,
        },
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                GWL_EXSTYLE, GetClientRect, GetParent, GetWindowLongW, LWA_ALPHA,
                SetLayeredWindowAttributes, SetWindowLongW, WS_EX_LAYERED,
            },
        },
    },
    core::{Error, Result},
};

thread_local! {
    static HOSTS: RefCell<HashMap<isize, Host>> = RefCell::default();
}

struct Host {
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
    children: HashMap<isize, (IDCompositionVisual, IDCompositionRectangleClip)>,
}

impl Host {
    fn new(hwnd: HWND) -> Result<Self> {
        unsafe {
            let device: IDCompositionDevice = DCompositionCreateDevice(None::<&IDXGIDevice>)?;
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root = device.CreateVisual()?;
            target.SetRoot(&root)?;
            Ok(Self {
                device,
                _target: target,
                root,
                children: HashMap::new(),
            })
        }
    }

    fn remove(&mut self, hwnd: HWND) -> Result<()> {
        if let Some((visual, _)) = self.children.remove(&(hwnd.0 as isize)) {
            unsafe {
                set_layered(hwnd, false)?;
                self.root.RemoveVisual(&visual)?;
                self.device.Commit()?;
            }
        }
        Ok(())
    }
}

unsafe fn set_layered(hwnd: HWND, enabled: bool) -> Result<()> {
    let flag = WS_EX_LAYERED.0 as i32;
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let next = if enabled { style | flag } else { style & !flag };
        SetWindowLongW(hwnd, GWL_EXSTYLE, next);
        if GetWindowLongW(hwnd, GWL_EXSTYLE) & flag != next & flag {
            return Err(Error::from_thread());
        }
        if enabled {
            // A nonzero alpha keeps WebView2's native window available for input.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
        }
        Ok(())
    }
}

pub(crate) fn apply(platform: &PlatformWebview, radii: [[f64; 2]; 4]) -> Result<()> {
    let mut hwnd = HWND::default();
    unsafe { platform.controller().ParentWindow(&mut hwnd)? };
    let parent = unsafe { GetParent(hwnd)? };
    let window_key = hwnd.0 as isize;
    let parent_key = parent.0 as isize;

    HOSTS.with_borrow_mut(|hosts| {
        if radii.iter().all(|&[x, y]| x <= 0.0 || y <= 0.0) {
            if let Some(host) = hosts.get_mut(&parent_key) {
                host.remove(hwnd)?;
                if host.children.is_empty() {
                    hosts.remove(&parent_key);
                }
            }
            return Ok(());
        }

        let host = match hosts.entry(parent_key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(Host::new(parent)?),
        };
        let mut bounds = RECT::default();
        let mut origin = [POINT::default()];
        unsafe {
            GetClientRect(hwnd, &mut bounds)?;
            MapWindowPoints(Some(hwnd), Some(parent), &mut origin);
        }
        let (width, height) = (f64::from(bounds.right), f64::from(bounds.bottom));
        let dpi_scale = f64::from(unsafe { GetDpiForWindow(hwnd) }) / 96.0;
        let scale = dpi_scale
            .min(width / (radii[0][0] + radii[1][0]))
            .min(width / (radii[3][0] + radii[2][0]))
            .min(height / (radii[0][1] + radii[3][1]))
            .min(height / (radii[1][1] + radii[2][1]));
        // Grow the clip and its rounded radii together to keep the arc centers in place.
        let outset = 1.0_f32;
        let [[tlx, tly], [trx, try_], [brx, bry], [blx, bly]] = radii.map(|[x, y]| {
            if x > 0.0 && y > 0.0 {
                [(x * scale) as f32 + outset, (y * scale) as f32 + outset]
            } else {
                [0.0, 0.0]
            }
        });

        unsafe {
            let (visual, clip) = match host.children.get(&window_key) {
                Some((visual, clip)) => (visual.clone(), clip.clone()),
                None => {
                    let visual = host.device.CreateVisual()?;
                    let clip = host.device.CreateRectangleClip()?;
                    clip.SetLeft2(-outset)?;
                    clip.SetTop2(-outset)?;
                    visual.SetClip(&clip)?;
                    visual.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
                    (visual, clip)
                }
            };
            visual.SetOffsetX2(origin[0].x as f32)?;
            visual.SetOffsetY2(origin[0].y as f32)?;
            clip.SetRight2(width as f32 + outset)?;
            clip.SetBottom2(height as f32 + outset)?;
            clip.SetTopLeftRadiusX2(tlx)?;
            clip.SetTopLeftRadiusY2(tly)?;
            clip.SetTopRightRadiusX2(trx)?;
            clip.SetTopRightRadiusY2(try_)?;
            clip.SetBottomRightRadiusX2(brx)?;
            clip.SetBottomRightRadiusY2(bry)?;
            clip.SetBottomLeftRadiusX2(blx)?;
            clip.SetBottomLeftRadiusY2(bly)?;

            if host.children.contains_key(&window_key) {
                return host.device.Commit();
            }

            let result = (|| {
                set_layered(hwnd, true)?;
                visual.SetContent(&host.device.CreateSurfaceFromHwnd(hwnd)?)?;
                host.root
                    .AddVisual(&visual, true, None::<&IDCompositionVisual>)?;
                host.device.Commit()
            })();
            if result.is_err() {
                let _ = host.root.RemoveVisual(&visual);
                let _ = host.device.Commit();
                let _ = set_layered(hwnd, false);
            }
            result?;
            host.children.insert(window_key, (visual, clip));
            Ok(())
        }
    })
}
