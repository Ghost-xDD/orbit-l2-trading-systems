use radar_core::detector::decode_pool_created;

#[test]
fn decodes_vibecat_pool_with_weth_token0() {
    // token0 = WETH, token1 = VIBECAT for this pool (verified live)
    let weth = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
    let vibecat = "0x2355431b83b1a8e40172d099d90243d8d666b56b";
    let pool = "0x2d71816d8c5017524051f9b7ccf4ed0eae620383";
    let launch = decode_pool_created(weth, vibecat, 10000, pool, 1234).unwrap();
    assert_eq!(launch.token_address.to_lowercase(), vibecat);
    assert!(launch.weth_is_token0);
    assert_eq!(launch.pool_address.to_lowercase(), pool);
}

#[test]
fn decodes_manhood_pool_with_weth_token1() {
    // token0 = MANHOOD, token1 = WETH (verified live)
    let manhood = "0x0381c1050d2c03e26ec59206af13486af3a58ec2";
    let weth = "0x0bd7d308f8e1639fab988df18a8011f41eacad73";
    let pool = "0x03e6b317f6ea6e4eb96b33ec760f07a8c767e875";
    let launch = radar_core::detector::decode_pool_created(manhood, weth, 10000, pool, 42).unwrap();
    assert_eq!(launch.token_address, manhood);
    assert!(!launch.weth_is_token0);
    assert_eq!(launch.pool_address, pool);
    assert_eq!(launch.launch_block, 42);
}

#[test]
fn rejects_pool_without_weth() {
    let a = "0x1111111111111111111111111111111111111111";
    let b = "0x2222222222222222222222222222222222222222";
    let pool = "0x3333333333333333333333333333333333333333";
    assert!(decode_pool_created(a, b, 10000, pool, 1).is_none());
}
