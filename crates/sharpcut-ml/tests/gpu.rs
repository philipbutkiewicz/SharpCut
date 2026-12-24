use sharpcut_ml::{Accel, Detector, Provider, testmodel};

#[test]
fn the_gpu_finds_what_the_cpu_finds() {
    let dir = tempfile::tempdir().unwrap();
    testmodel::write(dir.path()).unwrap();
    let mut cpu = Detector::load(dir.path(), Accel::Cpu).unwrap();
    let mut auto = Detector::load(dir.path(), Accel::Auto).unwrap();
    if auto.provider() == Provider::Cpu {
        eprintln!("SKIPPED the_gpu_finds_what_the_cpu_finds: no GPU");
        return;
    }
    for level in [0, 150, 255] {
        let picture = vec![level; 32 * 32 * 3];
        let a = cpu.detect(&picture, 32, 32, 0.5).unwrap();
        let b = auto.detect(&picture, 32, 32, 0.5).unwrap();
        assert_eq!(a.len(), b.len(), "{level}: {a:?} {b:?}");
        for (a, b) in a.iter().zip(&b) {
            let near = [
                (a.score, b.score),
                (a.x, b.x),
                (a.y, b.y),
                (a.w, b.w),
                (a.h, b.h),
            ];
            assert!(
                a.class == b.class && near.iter().all(|(a, b)| (a - b).abs() < 0.01),
                "{level}: {a:?} {b:?}"
            );
        }
    }
}
