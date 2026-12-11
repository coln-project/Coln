$out_dir = 'build';
$aux_dir = 'build';
add_cus_dep('lhs', 'tex', 0, 'lhs2tex');
sub lhs2tex { system("lhs2TeX -o \"$_[0].tex\" \"$_[0].lhs\""); }
