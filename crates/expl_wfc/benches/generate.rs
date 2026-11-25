use criterion::{criterion_group, criterion_main, Criterion};
use expl_hexgrid::{
    layout::{HexagonalGridLayout, SquareGridLayout},
    Grid,
};
use expl_wfc::{
    tile::{extract_tiles, standard_tile_transforms},
    util::{wrap_grid, LoadGrid},
    Generator, Seed, Template,
};
use std::{fs::File, hint::black_box, io, time::Duration};

fn sample_grid() -> Result<Grid<HexagonalGridLayout, char>, &'static str> {
    let mut file =
        io::BufReader::new(File::open("res/test.txt").map_err(|_| "failed to open file")?);
    Grid::<HexagonalGridLayout, char>::load(&mut file).map_err(|_| "infallible")
}

fn template_from_grid(input: &Grid<HexagonalGridLayout, char>) -> Template<char> {
    let transforms = standard_tile_transforms();
    Template::from_tiles(extract_tiles(input, &transforms))
}

fn generate_hexagonal_from_template(
    template: &Template<char>,
    seed: Seed,
) -> Grid<HexagonalGridLayout, char> {
    let mut generator = Generator::new_with_seed(template, seed).unwrap();
    generator.run().unwrap();
    generator.export().unwrap()
}

fn generate_square_from_template(
    template: &Template<char>,
    seed: Seed,
) -> Grid<SquareGridLayout, char> {
    let mut generator = Generator::new_with_seed(template, seed).unwrap();
    generator.run().unwrap();
    generator.export().unwrap()
}

fn generate_full(
    grid: &Grid<HexagonalGridLayout, char>,
    seed: Seed,
) -> Grid<HexagonalGridLayout, char> {
    let template = template_from_grid(grid);
    generate_hexagonal_from_template(&template, seed)
}

pub fn benchmark_load_template(c: &mut Criterion) {
    let grid = sample_grid().unwrap();
    let wrapped_input = wrap_grid(grid);
    c.bench_function("load_template", |b| {
        b.iter(|| template_from_grid(black_box(&wrapped_input)))
    });
}

pub fn benchmark_generate_full(c: &mut Criterion) {
    let grid = sample_grid().unwrap();
    let wrapped_input = wrap_grid(grid);
    let seed: Seed = "AAFP26SGQFDAYVCFVE".parse().unwrap();
    c.bench_function("generate_full", |b| {
        b.iter(|| generate_full(black_box(&wrapped_input), black_box(seed)))
    });
}

pub fn benchmark_generate_only(c: &mut Criterion) {
    let grid = sample_grid().unwrap();
    let wrapped_input = wrap_grid(grid);
    let seed: Seed = "AAFP26SGQFDAYVCFVE".parse().unwrap();
    let template = template_from_grid(&wrapped_input);
    c.bench_function("generate_only", |b| {
        b.iter(|| generate_hexagonal_from_template(black_box(&template), black_box(seed)))
    });
}

/// 128x128 seeds from the corpus runner list (`corpus 128 --list-runs`) that finish within the
/// default budget, ~35 ms to ~45 ms per map. They were picked to also finish before backjumping
/// and with rejected-mask scoping alone, so the bench runs at every commit across those changes.
const LARGE_SEEDS: [&str; 5] = [
    "AGAIB7JO2KC26UBMEYTA",
    "AGAIB7L3HF6R3I5IL6FA",
    "AGAIB7J3XJTGDZLWSXNQ",
    "AGAIB7IGCYW2CUHORDXA",
    "AGAIB7J5SVDFIXM7OALA",
];

pub fn benchmark_generate_large(c: &mut Criterion) {
    let mut group = c.benchmark_group("slow");
    group.measurement_time(Duration::from_secs(60));
    group.sample_size(10);

    let grid = sample_grid().unwrap();
    let wrapped_input = wrap_grid(grid);
    let seeds: Vec<Seed> = LARGE_SEEDS
        .iter()
        .map(|seed| seed.parse().unwrap())
        .collect();
    let template = template_from_grid(&wrapped_input);
    group.bench_function("generate_large", |b| {
        b.iter(|| {
            for seed in &seeds {
                generate_square_from_template(black_box(&template), black_box(*seed));
            }
        })
    });
    group.finish();
}

criterion_group!(
    benches,
    benchmark_load_template,
    benchmark_generate_only,
    benchmark_generate_full,
    benchmark_generate_large
);
criterion_main!(benches);
