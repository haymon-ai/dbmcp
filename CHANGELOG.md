# Changelog
All notable changes to this project will be documented in this file. See [conventional commits](https://www.conventionalcommits.org/) for commit guidelines.

- - -
## [v0.28.0](https://github.com/haymon-ai/dbmcp/compare/a9f0ecb8f375a7e5a45906468faa004b07e64284..v0.28.0) - 2027-01-01

#### 💥 Breaking Changes
- (**app**) Sections::take takes `global: &Config`. A build on dbmcp-app that calls it directly must pass the loaded dbmcp config. - ([a9165d1](https://github.com/haymon-ai/dbmcp/commit/a9165d1916cbe7b60e58ff695e201bff3d2c7834))
- (**app**) Extension::close takes `deadline: tokio::time::Instant`. An extension that overrides close must add the parameter. - ([d64197e](https://github.com/haymon-ai/dbmcp/commit/d64197e8be317c88ec877533930e863d0905d6ee))
- (**app**) `ExtensionInit::entries` is a `watch::Receiver<Arc<Entries>>`. Read it with `init.entries.borrow().check(..)`, or clone the `Arc` out before an `.await`; await `entries.changed()` to see new Entries. - ([cebe0f9](https://github.com/haymon-ai/dbmcp/commit/cebe0f905edc4ac837056fd93bef7c0f6727abfa))
- (**app**) `Storage::changed` is removed. Implement `Storage::revision`, which returns an `i64` that changes when the stored YAML changes, and `Storage::woken`, which resolves when a new revision can be read (return `std::future::pending()` without such a signal). Both take `&self`; the app keeps the last revision seen. - ([2c68094](https://github.com/haymon-ai/dbmcp/commit/2c68094ef1526a1c7d6ad43af01334085ebc46d4))
- (**app**) `App::catalog` takes no `Setup`; `App::readiness`, `Setup`, `Readiness`, `Phase` and `Status` are no longer public. `ExtensionInit::reloads`, `ExtensionInit::status`, `Extension::open` and `App::entries` are removed, and `watch::Receiver<Vec<Document>>` no longer implements `Storage`. Migrate: `.catalog(c, Setup::FirstCall).readiness(Readiness::Catalog)` becomes `.catalog(c)`; `app.entries(options)` becomes `app.check(options).await.map(|(loaded, _)| loaded.entries)`; read reload outcomes in `Storage::settled`; serve extra unauthenticated routes outside dbmcp; write a `Storage` impl in place of a watch receiver. - ([54858c6](https://github.com/haymon-ai/dbmcp/commit/54858c67227bbe9812a4d8f0c2c1bc3734188288))
- (**app**) a broken source in a config file no longer stops the start or a reload (#829) - ([d685795](https://github.com/haymon-ai/dbmcp/commit/d68579548ced195da3aaca95ed3abcfbdeaa0b12))
- (**db**) with database.ssl on, a connection fails if the server certificate does not list database.host as a Subject Alternative Name. Set database.host to a name in the certificate, or set database.ssl_verify_identity: false. - ([ef3906f](https://github.com/haymon-ai/dbmcp/commit/ef3906f00422a36c7204746d5ee7df54be4a5058))
- (**postgres**) PGPASSWORD no longer fills an unset database.password. Set DBMCP_DB_PASSWORD, or `password: ${PGPASSWORD}` under `database` in a config file. - ([f6cebd0](https://github.com/haymon-ai/dbmcp/commit/f6cebd0c54f1d31c003046a5551f2a7c642b622d))
#### 🚀 Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) check extension sections against the dbmcp config (#882) - ([a9165d1](https://github.com/haymon-ai/dbmcp/commit/a9165d1916cbe7b60e58ff695e201bff3d2c7834)) - [@athopen](https://github.com/athopen)
- (**app**) add Extension::routes for pages beside /mcp (#881) - ([a2db45b](https://github.com/haymon-ai/dbmcp/commit/a2db45b22469e94df1c3875913d72940cad3a8f2)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) give each extension the limits it runs under (#880) - ([d64197e](https://github.com/haymon-ai/dbmcp/commit/d64197e8be317c88ec877533930e863d0905d6ee)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) follow the live entries in ExtensionInit (#879) - ([cebe0f9](https://github.com/haymon-ai/dbmcp/commit/cebe0f905edc4ac837056fd93bef7c0f6727abfa)) - [@athopen](https://github.com/athopen)
- (**app**) start with the storage's fallback when the newest config fails (#876) - ([f82c3c6](https://github.com/haymon-ai/dbmcp/commit/f82c3c66ed97d55ca2fb27bb0bb16aca65561512)) - [@athopen](https://github.com/athopen)
- (**app**) export refuse and the async App::serve (#868) - ([cf9cc59](https://github.com/haymon-ai/dbmcp/commit/cf9cc59194c341d0b1294e091f478fde726ec83b)) - [@athopen](https://github.com/athopen)
- (**app**) re-export the ${} grammar with variables and is_reference (#864) - ([92ef5fe](https://github.com/haymon-ai/dbmcp/commit/92ef5fe08e4de83000002aa025b1843056b5e433)) - [@athopen](https://github.com/athopen)
- (**app**) every config check judges authentication and model files as a start does (#860) - ([e033e24](https://github.com/haymon-ai/dbmcp/commit/e033e240df50de9907831622b2357f25af625521)) - [@athopen](https://github.com/athopen)
- (**app**) export what a catalog needs (#833) - ([5617865](https://github.com/haymon-ai/dbmcp/commit/5617865d679c0493ce31604d7577c0dd6b513b2f)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) a broken source in a config file no longer stops the start or a reload (#829) - ([d685795](https://github.com/haymon-ai/dbmcp/commit/d68579548ced195da3aaca95ed3abcfbdeaa0b12)) - [@athopen](https://github.com/athopen)
- (**app**) serve sources from a catalog (#827) - ([9cba516](https://github.com/haymon-ai/dbmcp/commit/9cba516972c49d04303f140e5c75ddf401d91096)) - [@athopen](https://github.com/athopen)
- (**app**) let an extension announce changed tools (#823) - ([8a78eb6](https://github.com/haymon-ai/dbmcp/commit/8a78eb66fa3de6821efdf5ece23be7d550de6c54)) - [@athopen](https://github.com/athopen)
- (**app**) Extension::close (#817) - ([136cf10](https://github.com/haymon-ai/dbmcp/commit/136cf10923cc1d72042b9072a9b890fdb839713b)) - [@athopen](https://github.com/athopen)
- (**app**) log each lifecycle step change at debug level (#814) - ([5440938](https://github.com/haymon-ai/dbmcp/commit/5440938a37017a5f4b3562604e5aee57a8eaea69)) - [@athopen](https://github.com/athopen)
- (**app**) ExtensionInit.status (#797) - ([3d349b9](https://github.com/haymon-ai/dbmcp/commit/3d349b9f2e4836bc466ec0cf780e314c516b756b)) - [@athopen](https://github.com/athopen)
- (**app**) /readyz answers the lifecycle phase (#796) - ([13f9b15](https://github.com/haymon-ai/dbmcp/commit/13f9b1554b779abecaab0ff2150a5c5bc920bc78)) - [@athopen](https://github.com/athopen)
- (**app**) publish the lifecycle phase (#789) - ([1e2207f](https://github.com/haymon-ai/dbmcp/commit/1e2207f4d3b4a8eb4fa5319a32a6c9172ba2ca60)) - [@athopen](https://github.com/athopen)
- (**config**) check a source without the machine that serves it (#874) - ([e6ecb0e](https://github.com/haymon-ai/dbmcp/commit/e6ecb0ed6812fa27c24ac3195f8fb8f28538c977)) - [@athopen](https://github.com/athopen)
- (**config**) return structured problems from loads and entry checks (#867) - ([f20e1ab](https://github.com/haymon-ai/dbmcp/commit/f20e1abad245b0cefc7a9f9a5b29b05ca185f8d8)) - [@athopen](https://github.com/athopen)
- (**config**) add LoadOptions::stored_dir as the base for documents and Entries (#866) - ([ba50c05](https://github.com/haymon-ai/dbmcp/commit/ba50c054e0c8fa65fd1b9a108101837d449a4852)) - [@athopen](https://github.com/athopen)
- (**config**) export the settings and the source secrets read-only (#861) - ([58791d3](https://github.com/haymon-ai/dbmcp/commit/58791d322be2b6cb584690b0623005d8b08b727f)) - [@athopen](https://github.com/athopen)
- (**config**) check one source entry (#825) - ([347e056](https://github.com/haymon-ai/dbmcp/commit/347e056bffc24097fa09439115701da5092f1632)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**db**) check that the TLS certificate names the database host (#808) - ([ef3906f](https://github.com/haymon-ai/dbmcp/commit/ef3906f00422a36c7204746d5ee7df54be4a5058)) - [@athopen](https://github.com/athopen)
- (**mcp**) ask a guard once per caller when listing tools (#883) - ([eefa9ad](https://github.com/haymon-ai/dbmcp/commit/eefa9adc68e5d063234e542670742e65c5e6bcaf)) - [@athopen](https://github.com/athopen)
- (**mcp**) open a source at its first call (#826) - ([a15f1f0](https://github.com/haymon-ai/dbmcp/commit/a15f1f09cc8c70a5c807bdb76f53a1b71948e91f)) - [@athopen](https://github.com/athopen)
- (**mcp**) change a single source (#824) - ([ab1bb57](https://github.com/haymon-ai/dbmcp/commit/ab1bb57db164305c8caf3789e4b1e63c45712344)) - [@athopen](https://github.com/athopen)
- (**mcp**) a guard can hide a tool (#821) - ([09cd4b6](https://github.com/haymon-ai/dbmcp/commit/09cd4b6270ba4ded7bdd5565af1a97f3c3fb073b)) - [@athopen](https://github.com/athopen)
- (**mcp**) a guard can name the rule that decided (#818) - ([b685efd](https://github.com/haymon-ai/dbmcp/commit/b685efd98e1be030e572441f1c0c27696bb91923)) - [@athopen](https://github.com/athopen)
- (**mcp**) the SQL statement in Call and CallRecord (#816) - ([973f8b0](https://github.com/haymon-ai/dbmcp/commit/973f8b0d842162440ca35bde8c80b14db0e13602)) - [@athopen](https://github.com/athopen)
- (**telemetry**) count the sources of a catalog at the start (#871) - ([7673563](https://github.com/haymon-ai/dbmcp/commit/7673563652718442f4e68eeb6daa4427276d377e)) - [@athopen](https://github.com/athopen)
- (**telemetry**) dbmcp.config.reloads counter by refusal kind (#793) - ([a2c186d](https://github.com/haymon-ai/dbmcp/commit/a2c186d4affb2ff6b04b1c34ff2b2eae8dd1623e)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**app**) read the catalog again only when a reload changes its entries (#873) - ([322a4fa](https://github.com/haymon-ai/dbmcp/commit/322a4faca1c19cdb13aa8e1bcde1fa395c1a35f9)) - [@athopen](https://github.com/athopen)
- (**app**) refuse a wrong extension order or a duplicate plainly (#870) - ([945ba05](https://github.com/haymon-ai/dbmcp/commit/945ba0531f9db58b683dbaa439929b56ee948497)) - [@athopen](https://github.com/athopen)
- (**app**) settle the first storage load only once the transport listens (#869) - ([c154969](https://github.com/haymon-ai/dbmcp/commit/c154969772c5e416a33b3804e956f7c8cdeaa59d)) - [@athopen](https://github.com/athopen)
- (**app**) log the loader's warnings when a reload fails to load (#849) - ([e602d03](https://github.com/haymon-ai/dbmcp/commit/e602d039cdc047e7071a4e658e1c510cb950563c)) - [@athopen](https://github.com/athopen)
- (**app**) answer a stdio client when a start step panics (#820) - ([9d32a93](https://github.com/haymon-ai/dbmcp/commit/9d32a9356b30a668f0de3b2a7329696a366cb9fa)) - [@athopen](https://github.com/athopen)
- (**app**) keep loading a storage that stops changing (#819) - ([fda3b57](https://github.com/haymon-ai/dbmcp/commit/fda3b57391c0c16b473d993843c3e1287798eef2)) - [@athopen](https://github.com/athopen)
- (**app**) a panic in an extension's init refuses the start (#788) - ([656f5aa](https://github.com/haymon-ai/dbmcp/commit/656f5aae3aae76dd0cb7bb325080ca497af82bb1)) - [@athopen](https://github.com/athopen)
- (**config**) refuse null for an extension section that is a mapping (#865) - ([98149bd](https://github.com/haymon-ai/dbmcp/commit/98149bd6ffa3ac2ac46d94e952122f73a014d546)) - [@athopen](https://github.com/athopen)
- (**config**) name only the setting when a file is not found (#863) - ([6fece66](https://github.com/haymon-ai/dbmcp/commit/6fece66c7c830e53c906af8c17563f01d7621729)) - [@athopen](https://github.com/athopen)
- (**mysql**) keep the UPDATE OF columns in MariaDB trigger definitions (#815) - ([8da1775](https://github.com/haymon-ai/dbmcp/commit/8da17759c498e929883334b9995f5a7184621012)) - [@athopen](https://github.com/athopen)
- (**mysql**) keep expression parts in index definitions (#813) - ([db7e8e4](https://github.com/haymon-ai/dbmcp/commit/db7e8e46588f4a287ee0bbd3bb74c90f2bce2896)) - [@athopen](https://github.com/athopen)
- (**mysql**) keep long GROUP_CONCAT results in the detailed listings (#807) - ([873b222](https://github.com/haymon-ai/dbmcp/commit/873b2228aeb6618664de649fa856ce7c69792204)) - [@athopen](https://github.com/athopen)
- (**mysql**) split the events of MariaDB multi-event triggers (#798) - ([0299849](https://github.com/haymon-ai/dbmcp/commit/02998493ea327574d0f22af430fccf1d13d5e1eb)) - [@athopen](https://github.com/athopen)
- (**mysql**) escape key column names in the detailed table listing (#791) - ([3778a34](https://github.com/haymon-ai/dbmcp/commit/3778a34e00cff7fdb8b9670c8231d756dcfd339b)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**postgres**) ignore PGPASSWORD (#799) - ([f6cebd0](https://github.com/haymon-ai/dbmcp/commit/f6cebd0c54f1d31c003046a5551f2a7c642b622d)) - [@athopen](https://github.com/athopen)
- (**postgres**) keep PGHOSTADDR from overriding database.host (#790) - ([6a56026](https://github.com/haymon-ai/dbmcp/commit/6a56026b3e6b0062714baf88c0307e6a98029629)) - [@athopen](https://github.com/athopen)
- (**sqlite**) refuse ATTACH and DETACH in the write tool (#872) - ([8bbb9dd](https://github.com/haymon-ai/dbmcp/commit/8bbb9dd654bab9a757326d6843ccc0fbd21fbf21)) - [@athopen](https://github.com/athopen)
- list every setting in server.json and the docs (#847) - ([9d244d6](https://github.com/haymon-ai/dbmcp/commit/9d244d66373f49fac15b5bc375b513d639af5a46)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**app**) list only the /readyz answers a client can see (#806) - ([ad92bd7](https://github.com/haymon-ai/dbmcp/commit/ad92bd7b9184be19aa813b344c83aed00bb6c9c6)) - [@athopen](https://github.com/athopen)
- (**app**) say that an extension's init must not wait for serving (#804) - ([1d8afb3](https://github.com/haymon-ai/dbmcp/commit/1d8afb319aefa76f3fc6409474d7c5e198e64f0f)) - [@athopen](https://github.com/athopen)
- cut excess comments and docs (#780) - ([738c88e](https://github.com/haymon-ai/dbmcp/commit/738c88ecb284a9b9d3d2e93c159c3047730111d3)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**app**) Stored owns the storage start and its fallback (#884) - ([34a360a](https://github.com/haymon-ai/dbmcp/commit/34a360a17fc9de1bf7a17ec2b24db2c30b040142)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) see storage changes by revision, as a catalog's (#878) - ([2c68094](https://github.com/haymon-ai/dbmcp/commit/2c68094ef1526a1c7d6ad43af01334085ebc46d4)) - [@athopen](https://github.com/athopen)
- (**app**) erase each extension through one trait (#877) - ([23d1213](https://github.com/haymon-ai/dbmcp/commit/23d121360d692031b75316ddea6d22874d478f60)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) trim the public seam of dbmcp-app (#875) - ([54858c6](https://github.com/haymon-ai/dbmcp/commit/54858c67227bbe9812a4d8f0c2c1bc3734188288)) - [@athopen](https://github.com/athopen)
- (**app**) one Spare module decides the spare privacy model (#862) - ([7ad4948](https://github.com/haymon-ai/dbmcp/commit/7ad4948e0531ca3e0a144bb34a66221a732c5026)) - [@athopen](https://github.com/athopen)
- (**app**) make the App fields only app.rs reads private (#859) - ([fb977e6](https://github.com/haymon-ai/dbmcp/commit/fb977e6c6bae08757b429e0d15e271a5c0228c49)) - [@athopen](https://github.com/athopen)
- (**app**) remove App::require_guard (#858) - ([069f7ec](https://github.com/haymon-ai/dbmcp/commit/069f7ec43ec3cc986b8d99a8443f5e3678afd307)) - [@athopen](https://github.com/athopen)
- (**app**) inline App::start (#848) - ([1a71bbb](https://github.com/haymon-ai/dbmcp/commit/1a71bbb71d0096e99ab7d16baa014298662fb0f4)) - [@athopen](https://github.com/athopen)
- (**app**) split Seed from Start (#845) - ([9cfe5ce](https://github.com/haymon-ai/dbmcp/commit/9cfe5ce7180b21044525facba81d75e052784124)) - [@athopen](https://github.com/athopen)
- (**app**) the Reloader owns its state machine (#837) - ([d686ede](https://github.com/haymon-ai/dbmcp/commit/d686edef4f034d4e4b93829348908bb3d0db6de2)) - [@athopen](https://github.com/athopen)
- (**app**) one Fleet module behind the config / catalog split (#831) - ([da484f4](https://github.com/haymon-ai/dbmcp/commit/da484f43266ebbd9e8f868a4980f75e70b3063ce)) - [@athopen](https://github.com/athopen)
- (**app**) let Sources own how its sources are remounted (#830) - ([9ddc1e7](https://github.com/haymon-ai/dbmcp/commit/9ddc1e754018c24e54aa84e588127ddca5dc9282)) - [@athopen](https://github.com/athopen)
- (**app**) the start steps join the lifecycle loop (#812) - ([cc472df](https://github.com/haymon-ai/dbmcp/commit/cc472df5671159fd76692258ef43988294276dac)) - [@athopen](https://github.com/athopen)
- (**app**) answer every failed start from the lifecycle (#805) - ([e717a5c](https://github.com/haymon-ai/dbmcp/commit/e717a5cb1ffef8b6434016971f0028415576b332)) - [@athopen](https://github.com/athopen)
- (**app**) one lifecycle loop for serve, reload and shutdown (#801) - ([5047cea](https://github.com/haymon-ai/dbmcp/commit/5047cea3aee528833bb64d81132934771886a6f4)) - [@athopen](https://github.com/athopen)
- (**app**) reload loop as explicit states (#792) - ([c3138fe](https://github.com/haymon-ai/dbmcp/commit/c3138fef97ae67faf09a59a6dd951caa1db949fd)) - [@athopen](https://github.com/athopen)
- (**app**) split the hot-reload loop into its steps (#781) - ([17afc80](https://github.com/haymon-ai/dbmcp/commit/17afc80690eb0b4bd10058337bd30fdae9c130c6)) - [@athopen](https://github.com/athopen)
- (**app**) split the start into load and initialise (#782) - ([a9f0ecb](https://github.com/haymon-ai/dbmcp/commit/a9f0ecb8f375a7e5a45906468faa004b07e64284)) - [@athopen](https://github.com/athopen)
- (**mcp**) describe tools from the mode (#822) - ([9ea90ab](https://github.com/haymon-ai/dbmcp/commit/9ea90abe9c9b446536a39247aae9fbeb0f40f9ed)) - [@athopen](https://github.com/athopen)
- (**telemetry**) typed reload kinds, refusal gates and tool calls (#844) - ([6f2b780](https://github.com/haymon-ai/dbmcp/commit/6f2b7805d5df7c3559c56b943457cb31585367c8)) - [@athopen](https://github.com/athopen)
- (**types**) Gate parses from its spelling (#846) - ([c45bff5](https://github.com/haymon-ai/dbmcp/commit/c45bff5c13af7562883355cfc26d93117f8efc36)) - [@athopen](https://github.com/athopen)
- one tool-name rule, owned by SourceId (#843) - ([89d10f6](https://github.com/haymon-ai/dbmcp/commit/89d10f6d4623c8eaade4ddb1b4b048601023f234)) - [@athopen](https://github.com/athopen)
- Window owns its caps (#842) - ([78646ae](https://github.com/haymon-ai/dbmcp/commit/78646aee4307df3d1bc47ddd9a37c6e60a7a4083)) - [@athopen](https://github.com/athopen)
- one source-id rule, owned by SourceId (#836) - ([9f8ef9d](https://github.com/haymon-ai/dbmcp/commit/9f8ef9dcb2b14f742004942edd3365dbfc1fb3ca)) - [@athopen](https://github.com/athopen)
- remove the unused UnknownTableFunction error (#803) - ([224fa4a](https://github.com/haymon-ai/dbmcp/commit/224fa4a91a61e9e4f3429cd8bc6a081777ecda20)) - [@athopen](https://github.com/athopen)

- - -

## [v0.27.0](https://github.com/haymon-ai/dbmcp/compare/f361fa44ef87b328e6fd96cd564ebc56e96152f5..v0.27.0) - 2026-12-26

#### 💥 Breaking Changes
- (**mcp**) `CallRecord.verdict` is `Some(Decision::Unguarded)` for a server without guards, where it was `None`. `None` now means only that the call ended before the guards decided. A guard that takes longer than 10 seconds, alone or with the guards before it, refuses the call. - ([063f917](https://github.com/haymon-ai/dbmcp/commit/063f917e2320ebc12e803b1b2e8f015df1b77b84))
- (**mcp**) write `Verdict::Allow` as `Verdict::allow()` and `Verdict::Deny(refusal)` as `Verdict::deny(refusal)`. Matches on `Decision::Allowed` and `Decision::Denied` need `..`. - ([315d15f](https://github.com/haymon-ai/dbmcp/commit/315d15f6844604f17bde157e65ab5cb7a49eee21))
- (**app**) `Extension::init` takes a `&mut Hub` and returns a future. Write it as `async fn init(&mut self, init: ExtensionInit<..>, hub: &mut Hub)`. - ([22913b3](https://github.com/haymon-ai/dbmcp/commit/22913b3ee3d8175364f37280c1ee6ec189e37c7f))
- (**sql**) With query_timeout: 0, a cancelled call now runs KILL QUERY / pg_cancel_backend. Behind PgBouncer transaction mode or RDS Proxy without pinning, which earlier docs advised pairing with query_timeout: 0, this can cancel another client's statement on the same role; use PgBouncer session mode, or a positive query_timeout behind RDS Proxy. - ([73e3e6a](https://github.com/haymon-ai/dbmcp/commit/73e3e6ad7f09a0824ecb53734033bb6d63eb3b6c))
#### 🚀 Features
- (**app**) Extension::reconfigure (#771) - ([0d89aa3](https://github.com/haymon-ai/dbmcp/commit/0d89aa3d74ef58a75a1596ed33beef8f43799671)) - [@athopen](https://github.com/athopen)
- (**app**) Extension::guard and App::require_guard (#770) - ([fa37bf1](https://github.com/haymon-ai/dbmcp/commit/fa37bf1264d30adfe2605f0ff8c7cb4239447b72)) - [@athopen](https://github.com/athopen)
- (**app**) check a config without serving (#766) - ([e04f5ad](https://github.com/haymon-ai/dbmcp/commit/e04f5ad4dd5c16a989a0422bf528662666c3808e)) - [@athopen](https://github.com/athopen)
- (**app**) probe one source without mounting it (#764) - ([d48c38f](https://github.com/haymon-ai/dbmcp/commit/d48c38f8d38965b5750006faa2924b26979fe262)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**app**) async init and a typed registry (#765) - ([22913b3](https://github.com/haymon-ai/dbmcp/commit/22913b3ee3d8175364f37280c1ee6ec189e37c7f)) - [@athopen](https://github.com/athopen)
- (**app**) the Host check as a layer for extension routes (#758) - ([4e457c4](https://github.com/haymon-ai/dbmcp/commit/4e457c4ac21c9083daf56f3989d3c1abbd0d1661)) - [@athopen](https://github.com/athopen)
- (**app**) Extension::observer (#759) - ([c6bc94b](https://github.com/haymon-ai/dbmcp/commit/c6bc94b235fcf2f454d1c0f5044808305e98d671)) - [@athopen](https://github.com/athopen), Claude Opus 5.5, Claude Opus 5.5
- (**app**) an extension that authenticates (#755) - ([e34b379](https://github.com/haymon-ai/dbmcp/commit/e34b379320bcb12b9de553b97b0edd07850c28e8)) - [@athopen](https://github.com/athopen), Claude Opus 5.6, Claude Opus 5.6
- (**app**) report how each reload ended (#751) - ([9cec596](https://github.com/haymon-ai/dbmcp/commit/9cec596c3595187d3bb03c349e75d4b42fe369bc)) - [@athopen](https://github.com/athopen)
- (**app**) check a rebuilt source's connection before a hot reload swaps it in (#734) - ([33673c1](https://github.com/haymon-ai/dbmcp/commit/33673c19fd36e33406480dbd0c1fc654a1152550)) - [@athopen](https://github.com/athopen)
- (**app**) log the outcome of each hot reload as fields (#735) - ([8fa8f43](https://github.com/haymon-ai/dbmcp/commit/8fa8f43062755fe86e7cdd6a45e04e47d2daf0c0)) - [@athopen](https://github.com/athopen)
- (**app**) load a build's config documents from a Storage (#721) - ([21015dc](https://github.com/haymon-ai/dbmcp/commit/21015dc04422bbf8834bd72a7a262b9043f27d14)) - [@athopen](https://github.com/athopen)
- (**app**) let a build add config documents and reload triggers (#708) - ([63be293](https://github.com/haymon-ai/dbmcp/commit/63be2938a3711e1e17c2723258691448696a37b7)) - [@athopen](https://github.com/athopen)
- (**app**) pass reloaded config to extensions (#707) - ([221ffd1](https://github.com/haymon-ai/dbmcp/commit/221ffd1e0ac3d4d643717c258566b3be2e32f3b9)) - [@athopen](https://github.com/athopen)
- (**app**) hot reload sources when config files change (#706) - ([1fa99c2](https://github.com/haymon-ai/dbmcp/commit/1fa99c29ebda6772bc743902e605425fb5788765)) - [@athopen](https://github.com/athopen)
- (**app**) extensions on the App builder (#699) - ([a9b122f](https://github.com/haymon-ai/dbmcp/commit/a9b122f51ec18c3011c2419f60af3e3c848139a2)) - [@athopen](https://github.com/athopen)
- (**cli**) a public command a build can extend (#761) - ([39a72ac](https://github.com/haymon-ai/dbmcp/commit/39a72acb20ba0410dfc4d3b553ea3edaa5549de5)) - [@athopen](https://github.com/athopen)
- (**config**) export the root schema with its fragments (#763) - ([92360b6](https://github.com/haymon-ai/dbmcp/commit/92360b641a40748dbb8f259cd385a8b6adc15b8f)) - [@athopen](https://github.com/athopen)
- (**config**) load extra root sections beside the dbmcp settings (#698) - ([f361fa4](https://github.com/haymon-ai/dbmcp/commit/f361fa44ef87b328e6fd96cd564ebc56e96152f5)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**mcp**) one guards module decides who may call what (#775) - ([063f917](https://github.com/haymon-ai/dbmcp/commit/063f917e2320ebc12e803b1b2e8f015df1b77b84)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**mcp**) a guard can say why (#772) - ([315d15f](https://github.com/haymon-ai/dbmcp/commit/315d15f6844604f17bde157e65ab5cb7a49eee21)) - [@athopen](https://github.com/athopen)
- (**mcp**) a call id in Call and CallRecord (#773) - ([795fef6](https://github.com/haymon-ai/dbmcp/commit/795fef660912a8957926270d5dbcd4e9e38881e2)) - [@athopen](https://github.com/athopen)
- (**mcp**) list and describe only what the caller may call (#768) - ([8f8a9ed](https://github.com/haymon-ai/dbmcp/commit/8f8a9ed7d1d0d690b2a92f579349ac03023cecce)) - [@athopen](https://github.com/athopen)
- (**mcp**) the verdict in CallRecord (#769) - ([2e09013](https://github.com/haymon-ai/dbmcp/commit/2e0901304cced2707c953b9a3481fbd79a8ff88d)) - [@athopen](https://github.com/athopen)
- (**mcp**) CallGuard on tools/call (#767) - ([617eae3](https://github.com/haymon-ai/dbmcp/commit/617eae302be2e2ae7fc7bc376b32fd40e7afd8d5)) - [@athopen](https://github.com/athopen)
- (**mcp**) a before stage that can refuse the call (#762) - ([2cc47f7](https://github.com/haymon-ai/dbmcp/commit/2cc47f722fbfce9356b7ed6db0b68f279a167646)) - [@athopen](https://github.com/athopen)
- (**mcp**) the caller in CallRecord (#754) - ([64b6dec](https://github.com/haymon-ai/dbmcp/commit/64b6dec24d8132b00dad774ebcbfe3cbdb801e2d)) - [@athopen](https://github.com/athopen)
- (**mcp**) notify clients when the tool list changes (#702) - ([6faeb8f](https://github.com/haymon-ai/dbmcp/commit/6faeb8f285e2bae53b34966e571835c730d5af80)) - [@athopen](https://github.com/athopen)
- (**mcp**) swap the sources of a running server (#700) - ([f906f71](https://github.com/haymon-ai/dbmcp/commit/f906f71b63b40abea0927b078ef026661c06a025)) - [@athopen](https://github.com/athopen)
- (**ssh**) offer NIST curve and large DH group key exchanges (#779) - ([da3a496](https://github.com/haymon-ai/dbmcp/commit/da3a496ac52dd62c5dd04820a7b480041b885d4f)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**app**) close a refused reload's sources without panicking (#778) - ([257eda4](https://github.com/haymon-ai/dbmcp/commit/257eda4bae977aed131be49524944468b8d8c18a)) - [@athopen](https://github.com/athopen)
- (**app**) a pending extension edit no longer blocks source reloads (#757) - ([28f9448](https://github.com/haymon-ai/dbmcp/commit/28f94486d5a5c3e30354c575df6181b6d5a78bf5)) - [@athopen](https://github.com/athopen)
- (**app**) apply a policy-only reload while the database is down (#744) - ([4844eb4](https://github.com/haymon-ai/dbmcp/commit/4844eb499df39721bf1f757c6b2a241e92025915)) - [@athopen](https://github.com/athopen)
- (**app**) give an unreachable reload refusal its log kind (#736) - ([70e3294](https://github.com/haymon-ai/dbmcp/commit/70e329422321bb7c6c02da1e610624762485ca21)) - [@athopen](https://github.com/athopen)
- (**app**) retry a hot reload refused for a passing cause (#732) - ([ae16b81](https://github.com/haymon-ai/dbmcp/commit/ae16b81839c4dda42fc48ab73969475c5eafdbdc)) - [@athopen](https://github.com/athopen)
- (**app**) end serving when the hot reload task dies (#730) - ([c0ecb9d](https://github.com/haymon-ai/dbmcp/commit/c0ecb9ddf8b0d67574d80448bf0aaf574edc69ef)) - [@athopen](https://github.com/athopen)
- (**app**) report a panic by its location only (#728) - ([bab7eaa](https://github.com/haymon-ai/dbmcp/commit/bab7eaa8b75ae127a63d3ff2b5b287c8cddf6715)) - [@athopen](https://github.com/athopen)
- (**app**) reload a config file only once it stopped changing (#724) - ([994b18b](https://github.com/haymon-ai/dbmcp/commit/994b18b624b73f2c3730ee8cac92c162c2034f3e)) - [@athopen](https://github.com/athopen)
- (**deps**) bump serde-saphyr 2 → 3 (#747) - ([756ef5e](https://github.com/haymon-ai/dbmcp/commit/756ef5e1279ba140629d30b51a85aa6cc8e9f3f4)) - [@athopen](https://github.com/athopen)
- (**deps**) bump fancy-regex 0.20 → 0.22 (#746) - ([af238e7](https://github.com/haymon-ai/dbmcp/commit/af238e78eeb5a684eac6b5050e5f5bc674144bb5)) - [@athopen](https://github.com/athopen)
- (**deps**) update lockfile and bump mimalloc 0.1 → 3 (#741) - ([bceef49](https://github.com/haymon-ai/dbmcp/commit/bceef4932edd86d574d1b98934237e5e82246235)) - [@athopen](https://github.com/athopen)
- (**deps**) bump russh 0.65 → 0.67 (#738) - ([65160b2](https://github.com/haymon-ai/dbmcp/commit/65160b211cbd4c6823377c94ad60a6f8b784e70c)) - [@athopen](https://github.com/athopen)
- (**mcp**) answer a tool call that panics (#742) - ([d7cf03e](https://github.com/haymon-ai/dbmcp/commit/d7cf03e927bced4d57f39ce958c09500a1f0216b)) - [@athopen](https://github.com/athopen)
- (**mcp**) run one readiness ping per source (#733) - ([71c9cee](https://github.com/haymon-ai/dbmcp/commit/71c9ceeb20b95fb5d46b295ecf4cdb1879bf0324)) - [@athopen](https://github.com/athopen)
- (**mcp**) report ready once any source answers /readyz (#731) - ([3a8d66d](https://github.com/haymon-ai/dbmcp/commit/3a8d66d31240081d0a2ceb3eb4899779027e0019)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**sql**) kill a cancelled statement whatever query_timeout is (#745) - ([73e3e6a](https://github.com/haymon-ai/dbmcp/commit/73e3e6ad7f09a0824ecb53734033bb6d63eb3b6c)) - [@athopen](https://github.com/athopen)
- (**sql**) kill a cancelled call's statement and free its pool slot (#729) - ([af6819f](https://github.com/haymon-ai/dbmcp/commit/af6819f46309e90742099084fb82b92410076a1b)) - [@athopen](https://github.com/athopen)
- (**ssh**) back off after a failed connect (#725) - ([065a928](https://github.com/haymon-ai/dbmcp/commit/065a928876040bc41973a466776d3ec3c24d3545)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**app**) state that Storage::changed must be cancel-safe (#743) - ([ab74ac3](https://github.com/haymon-ai/dbmcp/commit/ab74ac3af8b72da33aad40e036e0a66b525ef9d5)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**app**) one snapshot of what the extensions contribute (#777) - ([92fa070](https://github.com/haymon-ai/dbmcp/commit/92fa070b41c40423e22c86e8b2babfc422d0244a)) - [@athopen](https://github.com/athopen)
- (**app**) one facade for the extension seam (#750) - ([75cc7ae](https://github.com/haymon-ai/dbmcp/commit/75cc7aeb0bfc46d638f4be3b2a38f5ca680a6a73)) - [@athopen](https://github.com/athopen)
- (**app**) return each built source as one value (#739) - ([c16b55c](https://github.com/haymon-ai/dbmcp/commit/c16b55cb7fc4e87220233a96654670dcb63a8061)) - [@athopen](https://github.com/athopen)
- (**app**) state a source build's failures in SourceError (#737) - ([0603813](https://github.com/haymon-ai/dbmcp/commit/0603813a3cf174be3dbfd79f65e9d551c56c4812)) - [@athopen](https://github.com/athopen)
- (**app**) hot reload and session housekeeping (#726) - ([9ccecdb](https://github.com/haymon-ai/dbmcp/commit/9ccecdb3727b61b6a8795282b7dc84c227e8a928)) - [@athopen](https://github.com/athopen)
- (**app**) make "a failed start is answered once" explicit (#723) - ([81e240b](https://github.com/haymon-ai/dbmcp/commit/81e240b12c1cd821cfd3d4a14944d6f9c3c8bfca)) - [@athopen](https://github.com/athopen)
- (**app**) replace the bon builder with App setters (#722) - ([f6e7e96](https://github.com/haymon-ai/dbmcp/commit/f6e7e9626ded56a5e6d72a42128c86777ef1bf67)) - [@athopen](https://github.com/athopen)
- (**app**) build each source on its own, tunnels by id (#704) - ([336a9fa](https://github.com/haymon-ai/dbmcp/commit/336a9fa5eb398115bb87ccb357eb3571e8f0391b)) - [@athopen](https://github.com/athopen)
- (**backend**) share the four tool shapes across the sources (#752) - ([60effee](https://github.com/haymon-ai/dbmcp/commit/60effeedf37924a56ff50d9ebfa8b478a57a5f8f)) - [@athopen](https://github.com/athopen)
- (**backend**) share the sources' mode-matrix tool text tests (#749) - ([2173b11](https://github.com/haymon-ai/dbmcp/commit/2173b11c19fbb1eac447351e891a72230b7bf8f9)) - [@athopen](https://github.com/athopen)
- (**backend**) share ToolError across the three sources (#748) - ([f0cc7dc](https://github.com/haymon-ai/dbmcp/commit/f0cc7dc38747a9bffe6d4bd8f375511942e13434)) - [@athopen](https://github.com/athopen)
- (**config**) rename hot_reload to hotreload (#710) - ([1242cff](https://github.com/haymon-ai/dbmcp/commit/1242cffe76e80fca806e3d209ef457dbfb9e3081)) - [@athopen](https://github.com/athopen)
- (**config**) list the files a load read in Loaded.files (#705) - ([75c3c32](https://github.com/haymon-ai/dbmcp/commit/75c3c32add6aacb1520856f77c10d60651146a9a)) - [@athopen](https://github.com/athopen)
- (**mcp**) run each tool call through one call pipeline (#774) - ([c2c7210](https://github.com/haymon-ai/dbmcp/commit/c2c721011d72b8cb5ba48b098e716beb123b0bcb)) - [@athopen](https://github.com/athopen)
- (**mcp**) hold the four tool shapes in dbmcp-mcp's tool module (#756) - ([57c85d0](https://github.com/haymon-ai/dbmcp/commit/57c85d01d33927a7c286b8b7295d7e450d5cf106)) - [@athopen](https://github.com/athopen)
- (**privacy**) build privacy from a key the caller keeps (#703) - ([73169fc](https://github.com/haymon-ai/dbmcp/commit/73169fcb76c425fec826735cd6038720f77c9bd7)) - [@athopen](https://github.com/athopen)
- (**types**) list each section's secrets in secrets() (#709) - ([1c3eb54](https://github.com/haymon-ai/dbmcp/commit/1c3eb545d3c378d39d947edc56ace9da47cf2384)) - [@athopen](https://github.com/athopen)

- - -

## [v0.26.0](https://github.com/haymon-ai/dbmcp/compare/6cfb4ff4350c417af0e76e794dea01d7ebe72d3f..v0.26.0) - 2026-12-19

#### 💥 Breaking Changes
- (**privacy**) `dbmcp_privacy::recognizers`, `validators` and `pattern` are private. `Recognizer` moves to `dbmcp_privacy::Recognizer` and keeps only its reads (`name`, `supported_entities`, `category`, `context`, `analyze`); its builder, `RecognizerError` and `Pattern::regex` are gone from the public interface. - ([add13a3](https://github.com/haymon-ai/dbmcp/commit/add13a33da2f292fd9acef0a0207418099b3678f))
#### 🚀 Features
- (**config**) rename source back to database (#687) - ([b9513c4](https://github.com/haymon-ai/dbmcp/commit/b9513c4c6d06cf59866d05704b9c0bbd3ab5e8a3)) - [@athopen](https://github.com/athopen)
- (**config**) serve several sources from one process (#684) - ([faf6712](https://github.com/haymon-ai/dbmcp/commit/faf671254b73038adefc9d8d095dbac9b5e3cc0e)) - [@athopen](https://github.com/athopen)
- (**helm**) document and test several sources (#685) - ([5cac7d5](https://github.com/haymon-ai/dbmcp/commit/5cac7d53e1c29c4d6cbccd4ba47574a68f881e63)) - [@athopen](https://github.com/athopen)
- (**mcp**) prefix tool names and merge instructions across sources (#677) - ([9c005a4](https://github.com/haymon-ai/dbmcp/commit/9c005a4ba4be487245ab7cf04396bcd6b100a6f6)) - [@athopen](https://github.com/athopen)
- (**plugin**) add sources in setup and rules per source in privacy (#686) - ([e368e29](https://github.com/haymon-ai/dbmcp/commit/e368e29881bcab3fe1241b1f01897cbe8ad3c711)) - [@athopen](https://github.com/athopen)
- (**telemetry**) move db.system.name onto points and count sources (#683) - ([db10e40](https://github.com/haymon-ai/dbmcp/commit/db10e40120f240c0d86335bd9a986c1d773165f1)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**mcp**) return refusal messages without redaction (#696) - ([888e311](https://github.com/haymon-ai/dbmcp/commit/888e311a97b963def63791644bb409a76df36316)) - [@athopen](https://github.com/athopen)
- (**mysql**) count the rows a RETURNING write returned on MariaDB (#694) - ([3eb2c63](https://github.com/haymon-ai/dbmcp/commit/3eb2c63ab44d60264914639313478e0259d2fa9a)) - [@athopen](https://github.com/athopen)
- (**plugin**) add a rule for every source to entries with their own rules (#690) - ([eaa3d99](https://github.com/haymon-ai/dbmcp/commit/eaa3d999a3581157fc3378971df172903b88da4b)) - [@athopen](https://github.com/athopen)
- (**privacy**) detect national phone numbers next to a phone keyword (#675) - ([0295971](https://github.com/haymon-ai/dbmcp/commit/029597142504d1170978531d0d42682e6204ea93)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- regenerate the privacy GIF with the read tool (#688) - ([5a53bab](https://github.com/haymon-ai/dbmcp/commit/5a53bab5185e61e9dd46598d2bdecca768f01c72)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**app**) build, probe and shut down every configured source (#680) - ([74e3df2](https://github.com/haymon-ai/dbmcp/commit/74e3df2d2baca664d03f9a84c35abd69d3302b1d)) - [@athopen](https://github.com/athopen)
- (**app**) build the configured source in its own module (#672) - ([5b29e97](https://github.com/haymon-ai/dbmcp/commit/5b29e97009d1e1f1c6e6e836fdc79bc3ddf0d68b)) - [@athopen](https://github.com/athopen)
- (**mcp**) render merged server instructions from a template (#695) - ([2f1a583](https://github.com/haymon-ai/dbmcp/commit/2f1a5838bbcc132f8314e5243a21f3e8cdad4fb5)) - [@athopen](https://github.com/athopen)
- (**mcp**) front the source with a non-generic Server and Mount (#676) - ([3bc94b4](https://github.com/haymon-ai/dbmcp/commit/3bc94b4f000a3b8bfb384cc871ea994bb05c98d4)) - [@athopen](https://github.com/athopen)
- (**privacy**) build every source's privacy in one call (#697) - ([825d0ae](https://github.com/haymon-ai/dbmcp/commit/825d0ae9c7237d0020f8a923acc8d324f0ca2b00)) - [@athopen](https://github.com/athopen)
- (**privacy**) draw one random key and load the NER model once per process (#679) - ([36b59f2](https://github.com/haymon-ai/dbmcp/commit/36b59f2da85fc82ee6f3afe4a5519515d80ec11e)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) make the recognizer catalog private (#678) - ([add13a3](https://github.com/haymon-ai/dbmcp/commit/add13a33da2f292fd9acef0a0207418099b3678f)) - [@athopen](https://github.com/athopen)
- (**sql**) settle the version check per source (#682) - ([472b079](https://github.com/haymon-ai/dbmcp/commit/472b079b0127aef3d9499ac5509b049ba7610c15)) - [@athopen](https://github.com/athopen)
- (**types**) fold rule lookup names inside Rules (#689) - ([56dc061](https://github.com/haymon-ai/dbmcp/commit/56dc0615c8a25dd862516532366292aab7a274cf)) - [@athopen](https://github.com/athopen)
- hold the sources in a list (#674) - ([4910a62](https://github.com/haymon-ai/dbmcp/commit/4910a62315a8fe2a1d1d6c8cc33a85ba4ab85df6)) - [@athopen](https://github.com/athopen)
- drop the unused Source::mode (#671) - ([7f0081b](https://github.com/haymon-ai/dbmcp/commit/7f0081b1c91ad4f94b964936386ce0b38bb6956c)) - [@athopen](https://github.com/athopen)
- drop the RuleBlocked conversion into ToolError (#669) - ([6cfb4ff](https://github.com/haymon-ai/dbmcp/commit/6cfb4ff4350c417af0e76e794dea01d7ebe72d3f)) - [@athopen](https://github.com/athopen)

- - -

## [v0.25.0](https://github.com/haymon-ai/dbmcp/compare/a581db2f286f0915477ef226a6c2ab6776c2b956..v0.25.0) - 2026-12-16

#### 💥 Breaking Changes
- (**mcp**) the dbmcp-server crate is published as dbmcp-mcp. - ([0cf1cc1](https://github.com/haymon-ai/dbmcp/commit/0cf1cc172ab50f381836b67a1d19e50aefb732d1))
- SqlError::Redaction is removed and SqlError::kind() returns ErrorKind instead of Option<ErrorKind>. - ([c418741](https://github.com/haymon-ai/dbmcp/commit/c418741030c8d77681ad14e4a79c5e8a33a20114))
- SqlError::ColumnPolicy and SqlError::gate() are removed; column-rule refusals are dbmcp_policy::RuleBlocked. - ([c418741](https://github.com/haymon-ai/dbmcp/commit/c418741030c8d77681ad14e4a79c5e8a33a20114))
- (**config**) the YAML key database.read_only is now database.readonly and DBMCP_DB_READ_ONLY is now DBMCP_DB_READONLY. The old YAML key fails startup as an unknown field; the old env name is ignored, so read-only mode stays on. The telemetry dbmcp.config.key value database.read_only is now database.readonly. - ([96f48aa](https://github.com/haymon-ai/dbmcp/commit/96f48aac0276043b9f4a398a719ba1aa4c13a223))
#### 🚀 Features
- (**server**) render instructions and tool texts per server mode (#655) - ([f87fc77](https://github.com/haymon-ai/dbmcp/commit/f87fc77aeddfb32606d23a4a289448cee0bd0955)) - [@athopen](https://github.com/athopen)
- (**sql**) allow SQLite PRAGMA reads in read (#646) - ([403d7d3](https://github.com/haymon-ai/dbmcp/commit/403d7d3d8f35973ede343d670b0cf72a72b6964a)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) allow cryptographic random and uuid functions under column rules (#635) - ([f3542aa](https://github.com/haymon-ai/dbmcp/commit/f3542aa4b37582f1bdfabb4a148d677abeb1b8dc)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**privacy**) stop checking the 9th character of German passport and ID card numbers (#634) - ([a581db2](https://github.com/haymon-ai/dbmcp/commit/a581db2f286f0915477ef226a6c2ab6776c2b956)) - [@athopen](https://github.com/athopen)
- (**sql**) refuse NUL bytes on PostgreSQL and in the validators (#650) - ([54e1d57](https://github.com/haymon-ai/dbmcp/commit/54e1d57e16dc83e1646b309866b44b1e53a9c73b)) - [@athopen](https://github.com/athopen)
- (**sql**) refuse PRAGMA in explain (#645) - ([0ec2f09](https://github.com/haymon-ai/dbmcp/commit/0ec2f09cc6c109dc541e4872a7fea4fa78039723)) - [@athopen](https://github.com/athopen)
- (**sql**) end every tier warning with the column-rule caveat (#643) - ([b6c7e1d](https://github.com/haymon-ai/dbmcp/commit/b6c7e1dec3a005fdb579060ef055a5fadd1b750a)) - [@athopen](https://github.com/athopen)
- (**sqlite**) refuse SQL that holds a NUL byte (#647) (#648) - ([ab41fb3](https://github.com/haymon-ai/dbmcp/commit/ab41fb33b6e175cc338bee07facac854c8f38f94)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**cli**) clone the database config for the tunnel address (#653) - ([f1653e0](https://github.com/haymon-ai/dbmcp/commit/f1653e0a410cab18cb4b0c89daae2a26466d3784)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**config**) rename read_only to readonly (#657) - ([96f48aa](https://github.com/haymon-ai/dbmcp/commit/96f48aac0276043b9f4a398a719ba1aa4c13a223)) - [@athopen](https://github.com/athopen)
- (**config**) drop the check for removed DBMCP_PII_* names (#656) - ([2ac5fb8](https://github.com/haymon-ai/dbmcp/commit/2ac5fb82f9e699f53769a8991199c00ac5ebb896)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**mcp**) rename dbmcp-server to dbmcp-mcp (#660) - ([0cf1cc1](https://github.com/haymon-ai/dbmcp/commit/0cf1cc172ab50f381836b67a1d19e50aefb732d1)) - [@athopen](https://github.com/athopen)
- (**mysql**) store the dialect on MysqlBackend (#636) - ([820b7db](https://github.com/haymon-ai/dbmcp/commit/820b7db30287ca75f52907e440e055239fd9c343)) - [@athopen](https://github.com/athopen)
- (**policy**) build Privacy once in cli::serve and pass it to the backends (#642) - ([932f3f5](https://github.com/haymon-ai/dbmcp/commit/932f3f5b964a11029062adf2a115028d5a8356e9)) - [@athopen](https://github.com/athopen)
- (**policy**) route the backends' privacy imports through dbmcp-policy (#637) - ([2924f75](https://github.com/haymon-ai/dbmcp/commit/2924f75c08937a4df9773c1cb86bb1c264fb93e3)) - [@athopen](https://github.com/athopen)
- (**privacy**) move items out of the recognizers and validators mod.rs files (#638) - ([cdfd89e](https://github.com/haymon-ai/dbmcp/commit/cdfd89eec8073094b5c75b0e6cbff7666ee1662f)) - [@athopen](https://github.com/athopen)
- (**server**) pick tools and instructions from one server Mode (#654) - ([e32b797](https://github.com/haymon-ai/dbmcp/commit/e32b79712c710872f7a12b4c063c7e9fdc8ddbd9)) - [@athopen](https://github.com/athopen)
- (**server**) register tools as definitions with one execution per request type (#652) - ([cbb1066](https://github.com/haymon-ai/dbmcp/commit/cbb1066879a7dba4b1f101bd3b3c0d25e5719538)) - [@athopen](https://github.com/athopen)
- (**server**) let objects closures capture search and add names (#641) - ([3e625c9](https://github.com/haymon-ai/dbmcp/commit/3e625c92c961fc4484f062273da38f2f38f35850)) - [@athopen](https://github.com/athopen)
- (**sql**) let pagination own the read tool's page decision (#640) - ([e495453](https://github.com/haymon-ai/dbmcp/commit/e4954535d5ecefa67fc0fb458a8baf7396f74565)) - [@athopen](https://github.com/athopen)
- (**sql**) move the explain validation rule into validation.rs (#639) - ([5390894](https://github.com/haymon-ai/dbmcp/commit/53908946672b11324f0070eadf8ed7319ff42259)) - [@athopen](https://github.com/athopen)
- record telemetry through a call observer (#668) - ([b03d065](https://github.com/haymon-ai/dbmcp/commit/b03d0654dcf4812a4e96e23921888ea46bf0d48d)) - [@athopen](https://github.com/athopen)
- move the lifecycle into dbmcp-app; dbmcp-cli only parses (#667) - ([9c292ef](https://github.com/haymon-ai/dbmcp/commit/9c292ef15557ad47afeec7d9e7f313b2fc9c7212)) - [@athopen](https://github.com/athopen)
- split Source into Source and Features (#666) - ([cbc2358](https://github.com/haymon-ai/dbmcp/commit/cbc23581844f36ddb53e73b22911fe33f3915691)) - [@athopen](https://github.com/athopen)
- seal the tool registry behind ToolManager (#665) - ([fa70998](https://github.com/haymon-ai/dbmcp/commit/fa70998718a2f9bed5f3e89c4b123716b95c033a)) - [@athopen](https://github.com/athopen)
- sources record catalog rounds through dbmcp-telemetry (#664) - ([432d27b](https://github.com/haymon-ai/dbmcp/commit/432d27ba7ca4d83f10efe2be195a890eed3a15de)) - [@athopen](https://github.com/athopen)
- move the shared tool types into dbmcp-source (#663) - ([43f2971](https://github.com/haymon-ai/dbmcp/commit/43f29718a9e9fbaa5f43734734c9f00aa1a91057)) - [@athopen](https://github.com/athopen)
- drop the Pinned prefix from the request types (#662) - ([e4b0a11](https://github.com/haymon-ai/dbmcp/commit/e4b0a11b49c94df0fcb4916aa2bd5d7ef68c0b72)) - [@athopen](https://github.com/athopen)
- name the database types sources (#661) - ([2384b68](https://github.com/haymon-ai/dbmcp/commit/2384b68ec93af78427de6abd7559ab888dab4576)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) split SqlError into dbmcp-sql-error and move policy errors out of it (#659) - ([c418741](https://github.com/haymon-ai/dbmcp/commit/c418741030c8d77681ad14e4a79c5e8a33a20114)) - [@athopen](https://github.com/athopen)

- - -

## [v0.24.0](https://github.com/haymon-ai/dbmcp/compare/3a64975111055b4226e8cf44030f8b7f5945e949..v0.24.0) - 2026-12-10

#### 💥 Breaking Changes
- (**privacy**) ambiguous passport, bank account and routing numbers get the neutral PASSPORT, BANK_ACCOUNT or BANK_CODE label, and hash tokens of these families change. - ([d3fef7d](https://github.com/haymon-ai/dbmcp/commit/d3fef7dff41a8fc00d8ce0a78bd7dee431e862ad))
- (**privacy**) a privacy.rules key holding a literal ?, [, ], {, } or , now changes meaning or stops startup; escape it with a class such as [?]. - ([a43ee1b](https://github.com/haymon-ai/dbmcp/commit/a43ee1b64b097d62cd2846bebce2aac021180751))
#### 🚀 Features
- (**ner**) check the logits shape when the model loads (#612) - ([9e5e258](https://github.com/haymon-ai/dbmcp/commit/9e5e25898de54cc50bc1f9150781bc602f435aa7)) - [@athopen](https://github.com/athopen)
- (**policy**) allow system variables under column rules unless session-only (#582) - ([ce0857c](https://github.com/haymon-ai/dbmcp/commit/ce0857c1224540b93ddb679a2c94c0c2dca586d5)) - [@athopen](https://github.com/athopen)
- (**postgres**) reset session state between tool calls (#598) - ([fc333bd](https://github.com/haymon-ai/dbmcp/commit/fc333bdad69011c14d67555ddeccffdbba36e7bb)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) label ambiguous country numbers by entity family (#609) - ([d3fef7d](https://github.com/haymon-ai/dbmcp/commit/d3fef7dff41a8fc00d8ce0a78bd7dee431e862ad)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) parse ? [..] {a,b} in privacy.rules keys (#547) - ([a43ee1b](https://github.com/haymon-ai/dbmcp/commit/a43ee1b64b097d62cd2846bebce2aac021180751)) - [@athopen](https://github.com/athopen)
- (**privacy**) shadow-check rule keys against all earlier rules (#545) - ([81a93a9](https://github.com/haymon-ai/dbmcp/commit/81a93a91ee32e1470707c8f3e41637dcd1781ef3)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) allow session-information built-ins under column rules (#581) - ([4772d04](https://github.com/haymon-ai/dbmcp/commit/4772d049f52eb43b3847a92cf2b1fafad17e0f68)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**deps**) bump p521 to 0.14.1 for RUSTSEC-2026-0662 (#631) - ([b578016](https://github.com/haymon-ai/dbmcp/commit/b5780164e3fb8568c8c280c4bcde65861b8ef8a8)) - [@athopen](https://github.com/athopen)
- (**deps**) bump serde to 1.0.230, replacing yanked 1.0.229 (#620) - ([ae45384](https://github.com/haymon-ai/dbmcp/commit/ae45384fad6c3215a936c2e1acb7bd903979b865)) - [@athopen](https://github.com/athopen)
- (**deps**) bump serde_json to 1.0.157 for three advisories (#602) - ([480d8ca](https://github.com/haymon-ai/dbmcp/commit/480d8cac6ffe99cc5b71379ee0a6bb77eb8faff0)) - [@athopen](https://github.com/athopen)
- (**mysql**) close the connection a write call used (#628) - ([fa7851d](https://github.com/haymon-ai/dbmcp/commit/fa7851d66d029aa9cd53ee0579da6f7757e33edb)) - [@athopen](https://github.com/athopen)
- (**mysql**) close pooled connections whose default database changed (#625) - ([325f47e](https://github.com/haymon-ai/dbmcp/commit/325f47e42cf7451bb69ca75689f8c7603d4694e2)) - [@athopen](https://github.com/athopen)
- (**policy**) refuse status counters and session variables under column rules (#580) - ([df65582](https://github.com/haymon-ai/dbmcp/commit/df6558279e145e073334301c8a6211ad35be6f40)) - [@athopen](https://github.com/athopen)
- (**policy**) name withheld built-ins and variables in column policy refusals (#577) - ([93e773a](https://github.com/haymon-ai/dbmcp/commit/93e773afb41bea90558b485e378fe595e02f229b)) - [@athopen](https://github.com/athopen)
- (**policy**) hide lastInsertId of a ruled write target (#578) - ([e720d22](https://github.com/haymon-ai/dbmcp/commit/e720d22825494ae62345e21211e570b13bfd3381)) - [@athopen](https://github.com/athopen)
- (**privacy**) stop country cues alone from supporting a match (#621) - ([92eead2](https://github.com/haymon-ai/dbmcp/commit/92eead245c0054dca7a7092831019a11fab49335)) - [@athopen](https://github.com/athopen)
- (**privacy**) match German keywords without umlauts, grouped Steuer-IDs and 5/5 Steuernummern (#613) - ([a972200](https://github.com/haymon-ai/dbmcp/commit/a972200bc53e3cda31f13e2ffbba2da7c042a4a3)) - [@athopen](https://github.com/athopen)
- (**privacy**) skip ID-shaped words the NER model tags as organisations (#615) - ([6013745](https://github.com/haymon-ai/dbmcp/commit/6013745546b6fc272eb6088899480a3587467697)) - [@athopen](https://github.com/athopen)
- (**privacy**) run the NER pass on error messages (#610) - ([84d79d2](https://github.com/haymon-ai/dbmcp/commit/84d79d2237947ab753b3212372b8c8fdb7845cfc)) - [@athopen](https://github.com/athopen)
- (**privacy**) match context keywords inside snake_case and camelCase words of text (#611) - ([dd0bbee](https://github.com/haymon-ai/dbmcp/commit/dd0bbee63ce1b574e4561a89d96c5405a04337a3)) - [@athopen](https://github.com/athopen)
- (**privacy**) validate the German VAT check digit (#607) - ([bf59c04](https://github.com/haymon-ai/dbmcp/commit/bf59c0431a4624cb1243997631c6f06124168839)) - [@athopen](https://github.com/athopen)
- (**privacy**) gate CVV and AWS secret-key recognizers on context keywords (#603) - ([e1056cd](https://github.com/haymon-ai/dbmcp/commit/e1056cd706bd11e0c3230a984d07d998ad312018)) - [@athopen](https://github.com/athopen)
- (**privacy**) redact US ZIP+4 postcodes whole (#604) - ([ebcc733](https://github.com/haymon-ai/dbmcp/commit/ebcc733f99f25d74741a5461a616dd417bc8f007)) - [@athopen](https://github.com/athopen)
- (**privacy**) fold rule keys and names per character (#528) - ([3a51bfb](https://github.com/haymon-ai/dbmcp/commit/3a51bfb9b24477b117c0692823313dd9f8548973)) - [@athopen](https://github.com/athopen)
- (**sql**) refuse USE in every statement of a write call (#623) - ([c1c3d9c](https://github.com/haymon-ai/dbmcp/commit/c1c3d9c09d3f3a041fd5221686a4cb8369425c2b)) - [@athopen](https://github.com/athopen)
- (**sql**) refuse reads under session settings that lex SQL unlike the validator - ([122f4ca](https://github.com/haymon-ai/dbmcp/commit/122f4ca63591ad492e1161e080f86df343fd9e36)) - athopen
- (**sql**) refuse sequence writes and row-locking clauses in read (#608) - ([a74b2ca](https://github.com/haymon-ai/dbmcp/commit/a74b2ca7c6c3021141004e58a1cb3ab7c171cfc2)) - [@athopen](https://github.com/athopen)
- (**sql**) refuse attribute notation on any FROM item that may be a scalar (#605) - ([0ad087d](https://github.com/haymon-ai/dbmcp/commit/0ad087d21247fbf3e24c267e8d7905b3628413c9)) - [@athopen](https://github.com/athopen)
- (**sql**) block PostgreSQL functions that run SQL text, and set_config (#597) - ([39a99ec](https://github.com/haymon-ai/dbmcp/commit/39a99ec839570905ee33de474f77f149ab15aa24)) - [@athopen](https://github.com/athopen)
- (**sql**) block dangerous functions called through PostgreSQL attribute notation (#575) - ([a50b105](https://github.com/haymon-ai/dbmcp/commit/a50b105c7e8e3fdab7c0d3ba22f877bc61ca1d2d)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) read PostgreSQL attribute notation as a call unless the field is proven (#574) - ([6350514](https://github.com/haymon-ai/dbmcp/commit/6350514743979a76314a3945e2c74a424a6bd736)) - [@athopen](https://github.com/athopen)
- make `Connection::pool` infallible and stop closing pools still in use (#579) - ([f02c2c8](https://github.com/haymon-ai/dbmcp/commit/f02c2c86296e77a84d2aa713eafe493a64861c7c)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**privacy**) note settings in PostgreSQL catalogs and trigger-set session settings (#606) - ([19c1fe5](https://github.com/haymon-ai/dbmcp/commit/19c1fe579d568ae7ffc5838d9ff1d4147acea03c)) - [@athopen](https://github.com/athopen)
- (**templates**) group template keys with braces (#554) - ([8065098](https://github.com/haymon-ai/dbmcp/commit/8065098957dfb0b00a5e4570cb0fb1d9522fa57a)) - [@athopen](https://github.com/athopen)
- slim CLAUDE.md and move detail into module docs (#543) - ([81b78c6](https://github.com/haymon-ai/dbmcp/commit/81b78c67c8946f46b9238049e8246d7093817258)) - [@athopen](https://github.com/athopen)
- fix wrong and stale statements (#530) - ([b677c62](https://github.com/haymon-ai/dbmcp/commit/b677c6279c7ff2da128efcf60fd8b1da00b586d5)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**env**) extract env handling into dbmcp-env (#560) - ([3b04f1d](https://github.com/haymon-ai/dbmcp/commit/3b04f1d26db84b087c250d1512ae6803c21b695d)) - [@athopen](https://github.com/athopen)
- (**ner**) extract the NER engine into dbmcp-ner (#556) - ([be5c263](https://github.com/haymon-ai/dbmcp/commit/be5c26362802aad3dd36e6300d1a85a47065ae3a)) - [@athopen](https://github.com/athopen)
- (**privacy**) inline bench corpus as const samples (#551) - ([8fe68ee](https://github.com/haymon-ai/dbmcp/commit/8fe68eeca2fd744d1e9a1cf6d4ce5523d2b288ec)) - [@athopen](https://github.com/athopen)
- (**privacy**) drop test-only serde derives and Entity serde impls (#550) - ([85e11ce](https://github.com/haymon-ai/dbmcp/commit/85e11ce1ca238003bafa820d3bfce66fbeb2e47c)) - [@athopen](https://github.com/athopen)
- (**server**) rename ToolHandler to Backend (#561) - ([2e878d0](https://github.com/haymon-ai/dbmcp/commit/2e878d06cc6c44a893020d13fb4be0307b4e4f70)) - [@athopen](https://github.com/athopen)
- (**server**) normalize blank request strings at parse (#549) - ([185b610](https://github.com/haymon-ai/dbmcp/commit/185b6102601554efbc70e58a21ecfab53fd79d07)) - [@athopen](https://github.com/athopen)
- (**server**) build server info in Server, backends give instructions (#548) - ([e09b14a](https://github.com/haymon-ai/dbmcp/commit/e09b14a5cf7454f430cda0f34ca057caf642c45e)) - [@athopen](https://github.com/athopen)
- (**server**) pass the call Outcome to ErrorContext (#525) - ([edd1e59](https://github.com/haymon-ai/dbmcp/commit/edd1e598bffa2614dd4bfbee6127ece358a91162)) - [@athopen](https://github.com/athopen)
- (**shutdown**) extract the shutdown signal into dbmcp-shutdown (#555) - ([f61ccae](https://github.com/haymon-ai/dbmcp/commit/f61ccae10b15873fefc6d095ac826b619f3bb76b)) - [@athopen](https://github.com/athopen)
- (**sql**) settle the version tier check in one place (#627) - ([5a17722](https://github.com/haymon-ai/dbmcp/commit/5a17722703b82353c6b118ddbc76294c06aa5303)) - [@athopen](https://github.com/athopen)
- (**sql**) move the MCP error conversion into each backend (#526) - ([516fbaf](https://github.com/haymon-ai/dbmcp/commit/516fbaf1c81377e74ffa890b930390e0208cada3)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) drop test-only Relation::new (#552) - ([227274d](https://github.com/haymon-ai/dbmcp/commit/227274d38a427f04447df6944c50b4fef4b74ce7)) - [@athopen](https://github.com/athopen)
- remove dead Connection default methods (#546) - ([551eb53](https://github.com/haymon-ai/dbmcp/commit/551eb53ac1f0bdcce9d818e1bc8488a184f810ec)) - [@athopen](https://github.com/athopen)
- hold rule keys as typed segments (#535) - ([3b8763a](https://github.com/haymon-ai/dbmcp/commit/3b8763aa0867345952d7106b6c0f43f32ea93769)) - [@athopen](https://github.com/athopen)
- remove dead items (#536) - ([89857d6](https://github.com/haymon-ai/dbmcp/commit/89857d66bdac885f69ff198ca96269572c03e342)) - [@athopen](https://github.com/athopen)
- extract the rule key matcher into dbmcp-miniglob (#531) - ([aedc750](https://github.com/haymon-ai/dbmcp/commit/aedc7503141c6e8466616cf85829b25adeb9ee04)) - [@athopen](https://github.com/athopen)
- settle the error boundary follow-ups (#527) - ([5458139](https://github.com/haymon-ai/dbmcp/commit/545813977094e17fef5b9f813ac2066113abbfdd)) - [@athopen](https://github.com/athopen)
- move shared error types into each crate's error.rs (#524) - ([3a64975](https://github.com/haymon-ai/dbmcp/commit/3a64975111055b4226e8cf44030f8b7f5945e949)) - [@athopen](https://github.com/athopen)

- - -

## [v0.23.0](https://github.com/haymon-ai/dbmcp/compare/2ca6286a22fbf5b9cb32a3bdb172324a5ce3cb56..v0.23.0) - 2026-12-04

#### 💥 Breaking Changes
- (**telemetry**) nothing is sent unless telemetry.mode: otlp (DBMCP_TELEMETRY_MODE=otlp) is set, also for your own collector set through telemetry.endpoint. - ([76aac19](https://github.com/haymon-ai/dbmcp/commit/76aac199dcebe07fd2a94fc9e7f166b964e79dfc))
- (**telemetry**) `telemetry.interval` is gone. A YAML config that still sets it fails startup as an unknown key; `DBMCP_TELEMETRY_INTERVAL` is ignored. - ([e053735](https://github.com/haymon-ai/dbmcp/commit/e0537355d1c42c39297d1c499414ca449e54a451))
#### 🚀 Features
- (**cli**) answer the stdio handshake with startup errors (#510) - ([5d8cd41](https://github.com/haymon-ai/dbmcp/commit/5d8cd41fc18486bb946666ca0393ff4852ea5d6e)) - [@athopen](https://github.com/athopen)
- (**privacy**) wildcard column keys in privacy.rules (#482) - ([86ebe9e](https://github.com/haymon-ai/dbmcp/commit/86ebe9ea7634acd109b62567e3a686d0db587f5c)) - Fabio Esposito
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**telemetry**) turn usage metrics off by default (#523) - ([76aac19](https://github.com/haymon-ai/dbmcp/commit/76aac199dcebe07fd2a94fc9e7f166b964e79dfc)) - [@athopen](https://github.com/athopen)
- (**telemetry**) count privacy.rules refusals by gate (#509) - ([b714111](https://github.com/haymon-ai/dbmcp/commit/b71411196c64616b7b194bf02f4e6ca18fbfd083)) - [@athopen](https://github.com/athopen)
- (**telemetry**) count process exits by closed reason (#507) - ([43ce9b6](https://github.com/haymon-ai/dbmcp/commit/43ce9b6572ca1e7855817c044279c4d0d3fd90dc)) - [@athopen](https://github.com/athopen)
- (**telemetry**) add policy catalog rounds histogram (#504) - ([b98f05c](https://github.com/haymon-ai/dbmcp/commit/b98f05c6a353b3f2eda2f94a20ac69fdfad5ff40)) - [@athopen](https://github.com/athopen)
- (**telemetry**) add tool output size histogram (#503) - ([2cd4459](https://github.com/haymon-ai/dbmcp/commit/2cd44596d785b7b8828be982b34812265af4a177)) - [@athopen](https://github.com/athopen)
- (**telemetry**) sample more config keys (#497) - ([17d6ed7](https://github.com/haymon-ai/dbmcp/commit/17d6ed7ee75b9dc85e0a057291de3995e1d92bbd)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**telemetry**) remove telemetry.interval and hard-code the export period (#487) - ([e053735](https://github.com/haymon-ai/dbmcp/commit/e0537355d1c42c39297d1c499414ca449e54a451)) - [@athopen](https://github.com/athopen)
- (**telemetry**) export at connect and after tool calls, bound the shutdown (#483) - ([1719b65](https://github.com/haymon-ai/dbmcp/commit/1719b654dd1d6e571a77204a65f334049f3497bb)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**cli**) exit at once only when the same signal repeats (#489) - ([42cd60c](https://github.com/haymon-ai/dbmcp/commit/42cd60c105a8f67f4d783f902bf78f72b9248378)) - [@athopen](https://github.com/athopen)
- (**deps**) bump pin-project-lite to 0.2.19 (#513) - ([de90a1b](https://github.com/haymon-ai/dbmcp/commit/de90a1bc703cf62393fce593b96c2bd8accb8a93)) - [@athopen](https://github.com/athopen)
- (**deps**) bump russh to 0.65.4 for three client advisories (#480) - ([b9cbc5f](https://github.com/haymon-ai/dbmcp/commit/b9cbc5fea318bacfb997eeadf15f83134c561853)) - dependabot[bot]
- (**policy**) log wildcard write rejections like other named gates (#499) - ([3210f12](https://github.com/haymon-ai/dbmcp/commit/3210f121599e6110c8019cd36d8702d885b06678)) - [@athopen](https://github.com/athopen)
- (**privacy**) rule every relation a wildcard key's table segments match (#520) - ([996280c](https://github.com/haymon-ai/dbmcp/commit/996280c89a2acbd1a4bfc3b6b73de8e942ba5f90)) - [@athopen](https://github.com/athopen)
- (**privacy**) keep exact rules on a stale column list, refuse every wildcard write (#500) - ([02c4007](https://github.com/haymon-ai/dbmcp/commit/02c4007d89be94ba1c1bc01cbf44efab9fbf7b45)) - [@athopen](https://github.com/athopen)
- (**telemetry**) restart the throttle window after a quiet spell (#488) - ([14be586](https://github.com/haymon-ai/dbmcp/commit/14be5867b46875ed7291bb5207fab2cc75c1b123)) - [@athopen](https://github.com/athopen)
- keep user SQL and client strings out of the stderr log (#496) - ([9ebcc70](https://github.com/haymon-ai/dbmcp/commit/9ebcc701ed4bbd513fa7775be594ab69f4dc7bbc)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**database**) match listed versions to the Supported versions (#477) - ([2ca6286](https://github.com/haymon-ai/dbmcp/commit/2ca6286a22fbf5b9cb32a3bdb172324a5ce3cb56)) - [@athopen](https://github.com/athopen)
- (**templates**) advise literal table prefixes, not wildcards (#519) - ([3ce18ea](https://github.com/haymon-ai/dbmcp/commit/3ce18eac6bcc801dccb07ac23424306befe56060)) - [@athopen](https://github.com/athopen)
- publish security.txt (RFC 9116) (#517) - ([42b6661](https://github.com/haymon-ai/dbmcp/commit/42b6661c779de8257f2d5170ef9a86b7713f2811)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**server**) make Server generic over its handler (#522) - ([7f76d76](https://github.com/haymon-ai/dbmcp/commit/7f76d76bf795d4b433c24796ee0f2ab4892f943a)) - [@athopen](https://github.com/athopen)
- (**server**) route tools without rmcp's macros (#521) - ([40250ce](https://github.com/haymon-ai/dbmcp/commit/40250ce16a6752b532ab38ace0e0ff1c758fca39)) - [@athopen](https://github.com/athopen)
- (**server**) finish query-tool pages in one step (#514) - ([090a08c](https://github.com/haymon-ai/dbmcp/commit/090a08cd9318f1cee4b7ff8ae0e621bd0bd37077)) - [@athopen](https://github.com/athopen)
- (**sql**) quote identifiers by dialect (#506) - ([c44d7ca](https://github.com/haymon-ai/dbmcp/commit/c44d7ca1536ecb8fa4bf333ec65305b537432b99)) - [@athopen](https://github.com/athopen)
- (**sql**) take one Dialect enum at every entry point (#478) - ([4d1d7af](https://github.com/haymon-ai/dbmcp/commit/4d1d7afe0476c8de53030276c16b20da719e1c95)) - [@athopen](https://github.com/athopen)
- run query-tool statements through one handler method (#505) - ([5a624a3](https://github.com/haymon-ai/dbmcp/commit/5a624a333fcce9819368c821de525822346b22d9)) - [@athopen](https://github.com/athopen)

- - -

## [v0.22.0](https://github.com/haymon-ai/dbmcp/compare/58bb20ab1d7fd8945b51c4bfe1448d57df44d75c..v0.22.0) - 2026-11-30

#### 💥 Breaking Changes
- (**privacy**) hash tokens and mask lengths of ruled JSON stored as text change once. - ([a7a2400](https://github.com/haymon-ai/dbmcp/commit/a7a24008ad50c4f09407d257dfd3d79c9981451c))
- (**privacy**) PII-shaped keys inside JSON values, which came back raw, now come back redacted under `privacy.mode: full`. - ([4fb7a8e](https://github.com/haymon-ai/dbmcp/commit/4fb7a8e3928b1f8429a957536a5cdce337482880))
- the listTables, listViews, listMaterializedViews, listTriggers, listFunctions, listProcedures, listDatabases, createDatabase, dropDatabase, and dropTable tools are removed; readQuery, writeQuery, and explainQuery are renamed to read, write, and explain; the list tools' `detailed` flag becomes `detail`. - ([f10925a](https://github.com/haymon-ai/dbmcp/commit/f10925abf5af7c285e8c2edfeee4674bfc1c6c23))
- the `objects` tool returns its page under `objects` instead of `entries`. - ([f10925a](https://github.com/haymon-ai/dbmcp/commit/f10925abf5af7c285e8c2edfeee4674bfc1c6c23))
#### 🚀 Features
- (**config**) load and resolve telemetry settings (#454) - ([9ba9314](https://github.com/haymon-ai/dbmcp/commit/9ba9314a178e4d264621f63e6998d2b40fc307ce)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) canonicalize ruled JSON stored as text before rewriting (#455) - ([a7a2400](https://github.com/haymon-ai/dbmcp/commit/a7a24008ad50c4f09407d257dfd3d79c9981451c)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) redact PII in JSON object keys under full mode (#450) - ([4fb7a8e](https://github.com/haymon-ai/dbmcp/commit/4fb7a8e3928b1f8429a957536a5cdce337482880)) - [@athopen](https://github.com/athopen)
- (**privacy**) add rule-only entities for privacy.rules (#443) - ([5cd4727](https://github.com/haymon-ai/dbmcp/commit/5cd4727baaf77d19b26dbb0ea665a85b67bed00f)) - [@athopen](https://github.com/athopen)
- (**privacy**) detect BIC/SWIFT codes (#442) - ([b318ff7](https://github.com/haymon-ai/dbmcp/commit/b318ff7759ac3735f9781302507cfd93c08fb992)) - [@athopen](https://github.com/athopen)
- (**sql**) record the first classified server line and tier (#452) - ([e851187](https://github.com/haymon-ai/dbmcp/commit/e85118782d13e39e881208e82f8f0c22157de483)) - [@athopen](https://github.com/athopen)
- (**telemetry**) sample one config setting per start (#475) - ([6409874](https://github.com/haymon-ai/dbmcp/commit/6409874577a7f0060b649c68d5347d7706cda148)) - [@athopen](https://github.com/athopen)
- (**telemetry**) add tool-call duration histogram (#474) - ([6650e4f](https://github.com/haymon-ai/dbmcp/commit/6650e4f13947f4dc7c674c79a8da17672a274b47)) - [@athopen](https://github.com/athopen)
- (**telemetry**) add MCP protocol version and transport (#472) - ([616031c](https://github.com/haymon-ai/dbmcp/commit/616031c95bca9bacf9c6a35eb7a3371ed4968a5c)) - [@athopen](https://github.com/athopen)
- (**telemetry**) jitter the export interval per process (#471) - ([5a7f08d](https://github.com/haymon-ai/dbmcp/commit/5a7f08d9cde34185a3a92e1052c22ebea8dc4c44)) - [@athopen](https://github.com/athopen)
- (**telemetry**) honour DO_NOT_TRACK (#470) - ([f770ad3](https://github.com/haymon-ai/dbmcp/commit/f770ad3d54572397c7984184908a870e74d2a54c)) - [@athopen](https://github.com/athopen)
- (**telemetry**) count tool calls and export from startup (#457) - ([5b9a1e6](https://github.com/haymon-ai/dbmcp/commit/5b9a1e6150187a0899892d89fcc2616ae49efe7c)) - [@athopen](https://github.com/athopen)
- (**telemetry**) add the dbmcp-telemetry crate (#456) - ([ba24cf5](https://github.com/haymon-ai/dbmcp/commit/ba24cf588db3d076179ec9a996314383f5e1ee44)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) reduce the tool surface to objects, read, write, and explain (#439) - ([f10925a](https://github.com/haymon-ai/dbmcp/commit/f10925abf5af7c285e8c2edfeee4674bfc1c6c23)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**deps**) bump curve25519-dalek to 5.1.0 for RUSTSEC-2026-0620 (#461) - ([d7d04cb](https://github.com/haymon-ai/dbmcp/commit/d7d04cba46242ee80f23e30890a0041d1989ebe6)) - [@athopen](https://github.com/athopen)
- (**docs**) keep query and hash on /docs/* redirects (#447) - ([1c6468c](https://github.com/haymon-ai/dbmcp/commit/1c6468ce0d0d3a4e5bbb3bd1b7a5e133ad13ebb6)) - [@athopen](https://github.com/athopen)
- (**docs**) collapse leading double slashes before hydration (#446) - ([8cc3f0b](https://github.com/haymon-ai/dbmcp/commit/8cc3f0b130c380e9e92ce79a36c946912d440ace)) - [@athopen](https://github.com/athopen)
- (**telemetry**) export over IPv4 when IPv6 is broken (#460) - ([6df86a7](https://github.com/haymon-ai/dbmcp/commit/6df86a7689edcce81fc17ba02133395dd499a096)) - [@athopen](https://github.com/athopen)
- correct private vulnerability reporting link (#435) - ([e1de86e](https://github.com/haymon-ai/dbmcp/commit/e1de86e532a90a0c3edf610583eeb56e2f7f000d)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**telemetry**) move the telemetry page under configuration and fix claims (#476) - ([140e411](https://github.com/haymon-ai/dbmcp/commit/140e411ffff17acab868545989087cd061b8c740)) - [@athopen](https://github.com/athopen)
- (**telemetry**) document telemetry and tag each install channel (#458) - ([2a3a14f](https://github.com/haymon-ai/dbmcp/commit/2a3a14f9912e88781e53ef06e9ca3bdca2cd675c)) - [@athopen](https://github.com/athopen)
- (**templates**) replace stand-in entities with rule-only entities (#444) - ([f601ecb](https://github.com/haymon-ai/dbmcp/commit/f601ecb38382f8057932cff0a4a0b58b5b4d455f)) - [@athopen](https://github.com/athopen)
- add privacy rules for popular applications (#438) - ([93a8fe5](https://github.com/haymon-ai/dbmcp/commit/93a8fe56769965567b10ffb86059297e870a8027)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**sql**) classify every SqlError by a value-free kind (#451) - ([d15bd61](https://github.com/haymon-ai/dbmcp/commit/d15bd61b7152d5414f8f2e5f9400c6ddfc8e01cf)) - [@athopen](https://github.com/athopen)
- (**telemetry**) resolve telemetry to a sink and a destination (#469) - ([337ac2b](https://github.com/haymon-ai/dbmcp/commit/337ac2b0ff9489f6e6c7bb3394c1001f78bd4d12)) - [@athopen](https://github.com/athopen)
- pass backend handlers only the config sections they use (#453) - ([061ebea](https://github.com/haymon-ai/dbmcp/commit/061ebea7ee7f4cbf79f1266293962968a9b555b8)) - [@athopen](https://github.com/athopen)
- colocate server-authored SQL in queries/ (#437) - ([3e04cc6](https://github.com/haymon-ai/dbmcp/commit/3e04cc63dea38b5431ab81064e13b0a1362f96bd)) - [@athopen](https://github.com/athopen)
- one tool type per tool, generic over pinning (#436) - ([b1fa779](https://github.com/haymon-ai/dbmcp/commit/b1fa779ffe6302b230a837f444ca6005d9ac036e)) - [@athopen](https://github.com/athopen)
- move shared config types into dbmcp-types (#434) - ([58bb20a](https://github.com/haymon-ai/dbmcp/commit/58bb20ab1d7fd8945b51c4bfe1448d57df44d75c)) - [@athopen](https://github.com/athopen)

- - -

## [v0.21.0](https://github.com/haymon-ai/dbmcp/compare/2a8aa1f92f4de2a0ec45aba1012891ee7b4f5936..v0.21.0) - 2026-11-24
#### 🚀 Features
- (**plugin**) ship Claude Code and Codex plugins (#433) - ([1e2f31c](https://github.com/haymon-ai/dbmcp/commit/1e2f31c96268d61452715cdd50aa2888cbf36a10)) - [@athopen](https://github.com/athopen)
- test every supported database version in CI and warn on others - ([bcc8f47](https://github.com/haymon-ai/dbmcp/commit/bcc8f47457b17a7b58ea183eb7c838bf93787395)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- consolidate project messaging (#432) - ([1f322ca](https://github.com/haymon-ai/dbmcp/commit/1f322cad95905031666cb2660d8fbaa91a204a7e)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- (**policy**) share the column-rules enforcement envelope (#431) - ([63a3de7](https://github.com/haymon-ai/dbmcp/commit/63a3de76326f88ff908caa3102e4fe33cc8bedf7)) - [@athopen](https://github.com/athopen)

- - -

## [v0.20.0](https://github.com/haymon-ai/dbmcp/compare/b4c48ee3f88b2cc27905877bbe0b0ba353bd6b39..v0.20.0) - 2026-11-23

#### 💥 Breaking Changes
- (**privacy**) the pii section is now privacy, and DBMCP_PII_* env vars are now DBMCP_PRIVACY_*. A YAML pii: section fails as an unknown field, and a set DBMCP_PII_* variable stops startup naming its replacement. pii.enabled and pii.ner_enabled are replaced by privacy.mode (none | rules | full), which now defaults to full: set privacy.mode: none (DBMCP_PRIVACY_MODE=none) to turn redaction off. NER runs under full when privacy.model is set. Without privacy.key, hash tokens use a random per-process key. The crate dbmcp-pii is renamed dbmcp-privacy. Redaction cost (regex, full): ~0.75 s per 1000-row x 10-column page, ~0.5 s per 64 KiB text cell. - ([41ed1af](https://github.com/haymon-ai/dbmcp/commit/41ed1af3782ac218feb94be3a45896951b74b256))
- (**sql-lineage**) readQuery rejects SHOW WARNINGS, SHOW ERRORS and SHOW COUNT(*) WARNINGS/ERRORS. - ([c0025e6](https://github.com/haymon-ai/dbmcp/commit/c0025e68163e227a7d924d9e0efd1b58caad58c7))
#### 🚀 Features
- (**mysql**) return MySQL 9 VECTOR values as number arrays (#377) - ([dbf0a6c](https://github.com/haymon-ai/dbmcp/commit/dbf0a6c5cf2564d6fc0298fc35431c518062d566)) - [@athopen](https://github.com/athopen)
- (**mysql**) enforce pii.rules column rules (#347) - ([58bec58](https://github.com/haymon-ai/dbmcp/commit/58bec5814529664186950db9229c5e2c3d26c440)) - [@athopen](https://github.com/athopen)
- (**pii**) accept shorter pii.rules column keys (#401) - ([5dc9acf](https://github.com/haymon-ai/dbmcp/commit/5dc9acf253c0791997f6330c081306d30e1501e2)) - [@athopen](https://github.com/athopen)
- (**pii**) redact ruled columns by position (#344) - ([cc2be20](https://github.com/haymon-ai/dbmcp/commit/cc2be209a6290d36b2efb5b220e2278870c985cd)) - [@athopen](https://github.com/athopen)
- (**pii**) plan column rules from lineage (#343) - ([69b13ba](https://github.com/haymon-ai/dbmcp/commit/69b13ba5ffe3cc2f5485c86573cdda0362ac99fb)) - [@athopen](https://github.com/athopen)
- (**policy**) prune explainQuery plans of ruled relations (#371) - ([1c68560](https://github.com/haymon-ai/dbmcp/commit/1c68560b14719e3d34f901bdeab5f5fa9cfc2890)) - [@athopen](https://github.com/athopen)
- (**postgres**) enforce pii.rules column rules (#346) - ([afc64b8](https://github.com/haymon-ai/dbmcp/commit/afc64b8a977beda27599dd4d6ae9cf90b581251d)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**privacy**) privacy on by default with privacy.mode (#416) - ([41ed1af](https://github.com/haymon-ai/dbmcp/commit/41ed1af3782ac218feb94be3a45896951b74b256)) - [@athopen](https://github.com/athopen)
- (**server**) add per-call explainQuery timeout (#394) - ([88e0dc0](https://github.com/haymon-ai/dbmcp/commit/88e0dc0b7c62599504a87e0b771538583df1030c)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) expand view bodies (#340) - ([f692c25](https://github.com/haymon-ai/dbmcp/commit/f692c253026bc299fdcf7e0d0f3be2e8c9e8406a)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) bind PostgreSQL whole-row references (#339) - ([033e0f2](https://github.com/haymon-ai/dbmcp/commit/033e0f2d9ace1446a34a12c730e219fed6ca50b5)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**sql-lineage**) mark built-in functions as known (#337) - ([c0025e6](https://github.com/haymon-ai/dbmcp/commit/c0025e68163e227a7d924d9e0efd1b58caad58c7)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) resolve columns against a catalog (#335) - ([817347b](https://github.com/haymon-ai/dbmcp/commit/817347b5f2d6afaef6e406a252add56674f7f7c5)) - [@athopen](https://github.com/athopen)
- (**sqlite**) enforce pii.rules column rules (#345) - ([b0ab848](https://github.com/haymon-ai/dbmcp/commit/b0ab848b3353e55e87618c7c1fae110311333840)) - [@athopen](https://github.com/athopen)
- (**sqlx-json**) read rows as ordered entries (#334) - ([46f0e4d](https://github.com/haymon-ai/dbmcp/commit/46f0e4d4f84abe60c2969dbf5746f3e3baa4e559)) - [@athopen](https://github.com/athopen)
- keep source key order in tool output (#356) - ([3f5b7b3](https://github.com/haymon-ai/dbmcp/commit/3f5b7b320b759edb158b478605fb1a138cea9530)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**deps**) bump url to 2.5.9 for RUSTSEC-2026-0592 (#417) - ([c3896df](https://github.com/haymon-ai/dbmcp/commit/c3896df88fb0082d742491d425336c887b73f014)) - [@athopen](https://github.com/athopen)
- (**mysql**) run explainQuery analyze as ANALYZE FORMAT=JSON on MariaDB (#395) - ([c71b304](https://github.com/haymon-ai/dbmcp/commit/c71b304273b60ed7af37209b8a4c2934a99c7493)) - [@athopen](https://github.com/athopen)
- (**pii**) refuse index and optimizer hints while column rules exist (#420) - ([fcafcde](https://github.com/haymon-ai/dbmcp/commit/fcafcded5a442c35f0a510510bd86224882f054b)) - [@athopen](https://github.com/athopen)
- (**pii**) hash column rules under a key global detection never uses (#418) - ([9b4303c](https://github.com/haymon-ai/dbmcp/commit/9b4303cbb03cb485f65ce93dd374090dd2cd84fa)) - [@athopen](https://github.com/athopen)
- (**pii**) stop select-list conditions on ruled columns from restoring the WHERE oracle (#412) - ([9b83240](https://github.com/haymon-ai/dbmcp/commit/9b83240bab3415013eee883744fabe5da7a2bd46)) - [@athopen](https://github.com/athopen)
- (**pii**) withhold MySQL out-of-range and too-long errors (#413) - ([c7fc0da](https://github.com/haymon-ai/dbmcp/commit/c7fc0da2723b53ae7beeda6f192fac66d64d5087)) - [@athopen](https://github.com/athopen)
- (**pii**) withhold PostgreSQL class-54 errors and refuse unknown cast types (#410) - ([68af0a8](https://github.com/haymon-ai/dbmcp/commit/68af0a8be9fc4f63fc6b088d030cdc5819c9ff46)) - [@athopen](https://github.com/athopen)
- (**pii**) refuse hash tokens of chosen, computed, or server-filled values (#404) - ([d522094](https://github.com/haymon-ai/dbmcp/commit/d5220944c31c5ab10de7fe30a956572260f4ef9e)) - [@athopen](https://github.com/athopen)
- (**pii**) skip NER spans that are listed codes or namespaced identifiers (#399) - ([d68031d](https://github.com/haymon-ai/dbmcp/commit/d68031d51058d71d6c6c348a91dc75e1e3f0fee0)) - [@athopen](https://github.com/athopen)
- (**pii**) label postcodes in generic columns as POSTCODE, not POSTCODE_DE (#397) - ([3333181](https://github.com/haymon-ai/dbmcp/commit/3333181da7fbefecce99d4e2db75f62d06a66a18)) - [@athopen](https://github.com/athopen)
- (**pii**) require context for checksum IDs that business numbers share (#396) - ([40bb18f](https://github.com/haymon-ai/dbmcp/commit/40bb18ff0c394c2edb92ac2747c0aa98ead9e93a)) - [@athopen](https://github.com/athopen)
- (**pii**) trim overlapping detections instead of dropping them (#378) - ([a0738a5](https://github.com/haymon-ai/dbmcp/commit/a0738a5c033c81137da278549aa23a067c975756)) - [@athopen](https://github.com/athopen)
- (**policy**) apply pii.rules across PostgreSQL inheritance and partitions (#385) - ([4f8c32f](https://github.com/haymon-ai/dbmcp/commit/4f8c32f7d5ae48753ea37cc03eebc2c217b37d89)) - [@athopen](https://github.com/athopen)
- (**policy**) deny relations by written name before the catalog fetch (#369) - ([9d25f1f](https://github.com/haymon-ai/dbmcp/commit/9d25f1f98944093e968e7c02356f46890002906f)) - [@athopen](https://github.com/athopen)
- (**policy**) allowlist MySQL and MariaDB SHOW forms under rules (#357) - ([8f08ccb](https://github.com/haymon-ai/dbmcp/commit/8f08ccbec60e626aa1eb6eff32fa3f77f4cf3171)) - [@athopen](https://github.com/athopen)
- (**sql**) reject MySQL comments the server reads differently from the parser (#415) - ([26039df](https://github.com/haymon-ai/dbmcp/commit/26039df022d1d8a15c1cefb91fb828260ccde724)) - [@athopen](https://github.com/athopen)
- (**sql**) reject executable comments on MySQL/MariaDB (#338) - ([6e6d853](https://github.com/haymon-ai/dbmcp/commit/6e6d853eb75dabf449fe2d9efe1e26650379b86c)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) match each server's star order over USING and NATURAL joins (#411) - ([588eb36](https://github.com/haymon-ai/dbmcp/commit/588eb36a820b13bd1110ea5690d96037207d5eee)) - [@athopen](https://github.com/athopen)
- (**sqlite**) filter COMMIT errors through value-free allowlist (#349) - ([32eb6e3](https://github.com/haymon-ai/dbmcp/commit/32eb6e36f325b347dc3fd3fd46b7af604470d8e7)) - [@athopen](https://github.com/athopen)
- refuse statements when database.backend mismatches the MySQL-family server (#370) - ([de754c1](https://github.com/haymon-ai/dbmcp/commit/de754c1f919c915d100954284a79c84aa88f6ccb)) - [@athopen](https://github.com/athopen)
- classify SHOW into a closed enum and refuse SHOW filters (#359) - ([2519a5e](https://github.com/haymon-ai/dbmcp/commit/2519a5ea3ce16de68e83a1e2098a7524ec9be16a)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**mysql**) document MariaDB JSON columns returned as strings (#403) - ([ea768d6](https://github.com/haymon-ai/dbmcp/commit/ea768d6f228ab82919fd85be6830d31896cf397b)) - [@athopen](https://github.com/athopen)
- (**privacy**) document plan-chosen row order as a rank oracle (#421) - ([536e2a3](https://github.com/haymon-ai/dbmcp/commit/536e2a323e4b9efffc01a609eaa2024bf52ffb2f)) - [@athopen](https://github.com/athopen)
- (**privacy**) document column rules (#348) - ([4607f52](https://github.com/haymon-ai/dbmcp/commit/4607f52227dcbf3d2b80f16f5ddd76272537b766)) - [@athopen](https://github.com/athopen)
- (**sql**) remove stale InvalidIdentifier error docs (#390) - ([e333015](https://github.com/haymon-ai/dbmcp/commit/e3330154ed1b9cc202cc8dfb2f3cdacc4747ec9d)) - [@athopen](https://github.com/athopen)
- fix broken rustdoc intra-doc links (#393) - ([092f000](https://github.com/haymon-ai/dbmcp/commit/092f00052b7ea99e5ec1bbdda0ea1442e929b408)) - [@athopen](https://github.com/athopen)
- clarify explainQuery analyze behavior (#384) - ([b724548](https://github.com/haymon-ai/dbmcp/commit/b724548d779ab6dbf43cc0852e93a47262aaddd2)) - avaldivieso-meraki, Arian Valdivieso, athopen
#### 🚜 Refactoring
- (**policy**) decide error withholding in Planned (#355) - ([81d2a03](https://github.com/haymon-ai/dbmcp/commit/81d2a03c27b3bd85f329f1143d207ae610b81de8)) - [@athopen](https://github.com/athopen)
- (**policy**) own the result-side protocol in Planned (#354) - ([002b544](https://github.com/haymon-ai/dbmcp/commit/002b5441f617a960649f6a1b0bdefec4c6436cb4)) - [@athopen](https://github.com/athopen)
- (**policy**) plan shadowed create targets in the planner (#353) - ([cc27aed](https://github.com/haymon-ai/dbmcp/commit/cc27aed8c97172c9a23d174067d904a3ae91393b)) - [@athopen](https://github.com/athopen)
- (**policy**) move column-rules planner into dbmcp-policy (#352) - ([45b34ec](https://github.com/haymon-ai/dbmcp/commit/45b34ecdb8c5d49807889733ce65c57388c804ff)) - [@athopen](https://github.com/athopen)
- (**server**) drop method_not_found overrides now that rmcp 3.11 answers -32601 (#376) - ([88cf2e4](https://github.com/haymon-ai/dbmcp/commit/88cf2e41cba84b352cdce7d74b416bfe0e5c377f)) - [@athopen](https://github.com/athopen)
- extract truncate into dbmcp-truncate crate (#360) - ([4f2ba58](https://github.com/haymon-ai/dbmcp/commit/4f2ba587fb7893ceb12bc68b6d67dd3da9cd26e3)) - [@athopen](https://github.com/athopen)

- - -

## [v0.19.0](https://github.com/haymon-ai/dbmcp/compare/fb98def0fae51b8984215fac50cf7e7746bac488..v0.19.0) - 2026-11-16

#### ⚠ BREAKING CHANGES
- (**pii**) identifiable keyed-hash placeholders (#327) - ([68cf0bd](https://github.com/haymon-ai/dbmcp/commit/68cf0bdad816b20ec66522124ad1a9dcfaff37fd))
- dbmcp-sql Connection::read_json, execute_json, and fetch_read_only take a row sink; read_json returns () and execute_json returns (rows_affected, last_insert_id). - ([db9a650](https://github.com/haymon-ai/dbmcp/commit/db9a6501b3e8fd05cffe11247ca9c82ad33bb648))
- (**sql**) with read-only mode disabled, explainQuery no longer runs EXPLAIN ANALYZE of write statements (MySQL, MariaDB, PostgreSQL), and MySQL/MariaDB reject a plain EXPLAIN of a write statement. - ([d10d660](https://github.com/haymon-ai/dbmcp/commit/d10d6601df85cc072b2b4b1f19de6b250777ee4e))
#### 🚀 Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) identifiable keyed-hash placeholders (#327) - ([68cf0bd](https://github.com/haymon-ai/dbmcp/commit/68cf0bdad816b20ec66522124ad1a9dcfaff37fd)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) page readQuery inside the statement's own LIMIT (#326) - ([db9a650](https://github.com/haymon-ai/dbmcp/commit/db9a6501b3e8fd05cffe11247ca9c82ad33bb648)) - [@athopen](https://github.com/athopen)
- make every pooled connection a read-only session in read-only mode (#325) - ([436150d](https://github.com/haymon-ai/dbmcp/commit/436150dd0b9585dd831bfd4e528c29fafa6720e0)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**config**) drop serde-saphyr developer hints from YAML parse errors (#331) - ([129832d](https://github.com/haymon-ai/dbmcp/commit/129832d5ee2df40037c23300c029247a939bb326)) - [@athopen](https://github.com/athopen)
- (**sqlx-json**) return values that decoded to null on every backend (#328) - ([e5b3461](https://github.com/haymon-ai/dbmcp/commit/e5b3461bf4e294ce43de1bc0c53ffd9ebebab216)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- improve SEO and LLM readiness of the docs site (#321) - ([364b8bf](https://github.com/haymon-ai/dbmcp/commit/364b8bfe86fda0678f25dade3458402658cd4d4d)) - [@athopen](https://github.com/athopen)
- redesign the docs site and split it into small focused pages (#320) - ([fb98def](https://github.com/haymon-ai/dbmcp/commit/fb98def0fae51b8984215fac50cf7e7746bac488)) - [@athopen](https://github.com/athopen)
#### 🚜 Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**sql**) move read-only enforcement behind the Connection seam (#322) - ([d10d660](https://github.com/haymon-ai/dbmcp/commit/d10d6601df85cc072b2b4b1f19de6b250777ee4e)) - [@athopen](https://github.com/athopen)

- - -

## [v0.18.1](https://github.com/haymon-ai/dbmcp/compare/0c18eb5d7426d13fe0f6642e18b918a43baa8de8..v0.18.1) - 2026-11-11
#### 🐛 Bug Fixes
- (**release**) pin cosign-installer to an existing tag (#319) - ([0c18eb5](https://github.com/haymon-ai/dbmcp/commit/0c18eb5d7426d13fe0f6642e18b918a43baa8de8)) - [@athopen](https://github.com/athopen)

- - -

## [v0.18.0](https://github.com/haymon-ai/dbmcp/compare/1290287c73a1c30a9389178549ca8d900f05d284..v0.18.0) - 2026-11-11
#### 🚀 Features
- (**docker**) build image from source on distroless debian13 (#293) - ([3128e75](https://github.com/haymon-ai/dbmcp/commit/3128e75bdf52db4af21e89fd569157d8bf3df239)) - [@athopen](https://github.com/athopen)
- (**helm**) publish a Helm chart as OCI to GHCR (#291) - ([b71294e](https://github.com/haymon-ai/dbmcp/commit/b71294e9948771ce7df2b0bf3136c27dd4d4d3c8)) - [@athopen](https://github.com/athopen)
- (**http**) add /healthz and /readyz health probes (#289) - ([71291da](https://github.com/haymon-ai/dbmcp/commit/71291da2535eb2f450e1c63bc5f7d2ab59d3cd8e)) - [@athopen](https://github.com/athopen)
- (**release**) list the crates.io package in the MCP Registry (#288) - ([ee36c58](https://github.com/haymon-ai/dbmcp/commit/ee36c580cc09bf8cf5379c0de1c2b979a5a2628a)) - [@athopen](https://github.com/athopen)
- (**release**) publish checksums, attestations and image signatures (#287) - ([ee81918](https://github.com/haymon-ai/dbmcp/commit/ee819183954c1f6d727a98bf2ddf22ed613e0379)) - [@athopen](https://github.com/athopen)
- (**server**) add per-call readQuery timeout and explainQuery hint (#316) - ([b57b792](https://github.com/haymon-ai/dbmcp/commit/b57b792fcf79e9716e7c95b16fde24b0272df3bb)) - [@athopen](https://github.com/athopen)
- (**server**) cap query output per cell and per response (#314) - ([b19eef8](https://github.com/haymon-ai/dbmcp/commit/b19eef89924d67a9449ef50074d5fb8c5622abf7)) - [@athopen](https://github.com/athopen)
- (**server**) mark database content as untrusted data (#312) - ([8a9df3b](https://github.com/haymon-ai/dbmcp/commit/8a9df3bd24c6c9ed63c83b3f6ff69cee300271b4)) - [@athopen](https://github.com/athopen)
- (**server**) return rowsAffected and lastInsertId from writeQuery (#311) - ([a206404](https://github.com/haymon-ai/dbmcp/commit/a206404df9a657cd40676bc96b9990b6845c700c)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**release**) wait for npm before publishing to the MCP Registry (#286) - ([1290287](https://github.com/haymon-ai/dbmcp/commit/1290287c73a1c30a9389178549ca8d900f05d284)) - [@athopen](https://github.com/athopen)
- (**server**) clear MCP Inspector schema and definition findings (#292) - ([3e7cbd5](https://github.com/haymon-ai/dbmcp/commit/3e7cbd5d6052e706ec37a450a073b9e0610e373b)) - [@athopen](https://github.com/athopen)
- (**sql**) reject USE in readQuery and writeQuery (#309) - ([2fc61d0](https://github.com/haymon-ai/dbmcp/commit/2fc61d0abfc9014658ddb08f7a6e2215fe476f22)) - [@athopen](https://github.com/athopen)
- (**sql**) cancel timed-out queries on the database server (#308) - ([1d5accc](https://github.com/haymon-ai/dbmcp/commit/1d5acccdc9e2df12574abb2d16a7b02d116ced03)) - [@athopen](https://github.com/athopen)
- (**sqlite**) interrupt statements that exceed the query timeout (#315) - ([16330a3](https://github.com/haymon-ai/dbmcp/commit/16330a38fa4ec9bc3d5ad0b06f1d285eda88e380)) - [@athopen](https://github.com/athopen)
- (**sqlite**) open database read-only in read-only mode (#310) - ([fc6102e](https://github.com/haymon-ai/dbmcp/commit/fc6102e242a9350bd23d1c0ee6948f87d80f4dc6)) - [@athopen](https://github.com/athopen)
#### 📚 Documentation
- (**clients**) add one-click install buttons and per-client setup (#290) - ([0d0cceb](https://github.com/haymon-ai/dbmcp/commit/0d0cceb294b1fe26e69b59432b79c12930bc992e)) - [@athopen](https://github.com/athopen)
- (**pii**) list all 46 regex and 5 NER entities (#313) - ([e265331](https://github.com/haymon-ai/dbmcp/commit/e2653319aa19c7541680f49225fbcec41dbf2923)) - [@athopen](https://github.com/athopen)
- (**security**) document parse-level multi-statement blocking (#318) - ([ec36e25](https://github.com/haymon-ai/dbmcp/commit/ec36e253019863cb5ea5d665e4670cb4f06435ae)) - [@athopen](https://github.com/athopen)

- - -

## [v0.17.0](https://github.com/haymon-ai/dbmcp/compare/3cf71276757e3c41e59971487cb898134ed075de..v0.17.0) - 2026-11-07
#### 🚀 Features
- (**release**) publish npm launcher for npx installs (#285) - ([3cf7127](https://github.com/haymon-ai/dbmcp/commit/3cf71276757e3c41e59971487cb898134ed075de)) - [@athopen](https://github.com/athopen)

- - -

## [v0.16.0](https://github.com/haymon-ai/dbmcp/compare/fc178d0d0c9da52c9eb78382f34a2ca1592c8f51..v0.16.0) - 2026-11-04

#### ⚠ BREAKING CHANGES
- (**release**) no prebuilt binary for Intel macOS (x86_64-apple-darwin) is published anymore, and install.sh rejects Intel Macs. Use the Docker image instead. - ([850448f](https://github.com/haymon-ai/dbmcp/commit/850448f487d7b684d7ae732c1a5c6af829c984f9))
- (**config**) relative paths in env files no longer resolve against the working directory. - ([d95d067](https://github.com/haymon-ai/dbmcp/commit/d95d067ac8a0dd890bb91003aefebeff4db72c2a))
- (**config**) --config, --env and DBMCP_CONFIG are replaced by --config-file, --env-file and DBMCP_CONFIG_FILE. The public LoadOptions.config field is renamed config_files. - ([76de600](https://github.com/haymon-ai/dbmcp/commit/76de600dcba4c58adf3201f457d70c081c390fce))
- (**config**) every dbmcp-config module is private. ConfigError, Diagnostic, Source, the env setting table, expand_tilde, the section validate() methods, and LoadError::diagnostics() are no longer public. ssh::home_dir moves to the crate root as dbmcp_config::home_dir. - ([5d09a37](https://github.com/haymon-ai/dbmcp/commit/5d09a37ed3436c34a547c8946294d17ae63cd5e5))
- (**security**) in read-only mode, explainQuery on MySQL and MariaDB rejects plain EXPLAIN of INSERT, UPDATE and DELETE statements. - ([14fe562](https://github.com/haymon-ai/dbmcp/commit/14fe5627d0e2f50094013fa1f2062983a194a523))
- (**cli**) every per-setting CLI flag is removed, including --transport and --log-level; passing one is now a usage error. Use the matching DBMCP_* env var, the --env file, or the --config YAML file instead (see the migration table in the configuration docs). Boolean values now accept only 1/0/t/f/true/false (and TRUE/True/FALSE/False); yes/no/on/off are rejected. - ([dbf716d](https://github.com/haymon-ai/dbmcp/commit/dbf716dfb93568b580049a1e6034dd9ddbaf46d6))
- (**cli**) dbmcp_config::Secret and the secret module are removed; config fields holding credentials are Option<secrecy::SecretString>. - ([dbf716d](https://github.com/haymon-ai/dbmcp/commit/dbf716dfb93568b580049a1e6034dd9ddbaf46d6))
- (**cli**) the dbmcp-config enums (Transport, LogLevel, DatabaseBackend, PiiOperator, PiiCategory, StrictHostKeyChecking) no longer implement clap::ValueEnum. - ([dbf716d](https://github.com/haymon-ai/dbmcp/commit/dbf716dfb93568b580049a1e6034dd9ddbaf46d6))
- (**cli**) the stdio, http and version subcommands are removed. `dbmcp stdio ...` becomes `dbmcp ...`, `dbmcp http ...` becomes `dbmcp --transport http ...`, `dbmcp version` becomes `dbmcp --version`. MCP client configs drop `"args": ["stdio"]`. The Docker image no longer sets CMD; pass `--transport http` for HTTP. - ([fc178d0](https://github.com/haymon-ai/dbmcp/commit/fc178d0d0c9da52c9eb78382f34a2ca1592c8f51))
- (**cli**) every environment variable gains a DBMCP_ prefix (DB_HOST -> DBMCP_DB_HOST, PII_ENABLE -> DBMCP_PII_ENABLE, ...). Old names are ignored without warning: an unrenamed PII_ENABLE silently disables PII redaction, an unrenamed SSH_HOST silently connects without the tunnel, an unrenamed DB_READ_ONLY falls back to read-only. Rename .env files with: - ([fc178d0](https://github.com/haymon-ai/dbmcp/commit/fc178d0d0c9da52c9eb78382f34a2ca1592c8f51))
- (**cli**) HTTP options are ignored under stdio, but an unparsable value (e.g. DBMCP_HTTP_PORT=abc) now fails startup in every transport. - ([fc178d0](https://github.com/haymon-ai/dbmcp/commit/fc178d0d0c9da52c9eb78382f34a2ca1592c8f51))
#### 🚀 Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**cli**) load settings from env, env file, and YAML config (#264) - ([dbf716d](https://github.com/haymon-ai/dbmcp/commit/dbf716dfb93568b580049a1e6034dd9ddbaf46d6)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**cli**) replace transport subcommands with --transport flag and DBMCP_ env prefix (#263) - ([fc178d0](https://github.com/haymon-ai/dbmcp/commit/fc178d0d0c9da52c9eb78382f34a2ca1592c8f51)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**config**) resolve env-file paths against their file and expand ~ in config paths (#271) - ([d95d067](https://github.com/haymon-ai/dbmcp/commit/d95d067ac8a0dd890bb91003aefebeff4db72c2a)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**config**) load multiple config and env files (#270) - ([76de600](https://github.com/haymon-ai/dbmcp/commit/76de600dcba4c58adf3201f457d70c081c390fce)) - [@athopen](https://github.com/athopen)
- (**config**) validate dbmcp.yaml against an embedded JSON Schema (#267) - ([8c64651](https://github.com/haymon-ai/dbmcp/commit/8c6465188609eeb4d6b0f4f5bb362b15334072ea)) - [@athopen](https://github.com/athopen)
#### 🐛 Bug Fixes
- (**deps**) pin ort to 2.0.0-rc.10 to fix macOS release build - ([4af272c](https://github.com/haymon-ai/dbmcp/commit/4af272cc0df0dd55ec03693d75b2c35be4c34f6e)) - athopen
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**release**) drop Intel macOS release binary - ([850448f](https://github.com/haymon-ai/dbmcp/commit/850448f487d7b684d7ae732c1a5c6af829c984f9)) - athopen
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**security**) enforce read-only mode with read-only transactions - ([14fe562](https://github.com/haymon-ai/dbmcp/commit/14fe5627d0e2f50094013fa1f2062983a194a523)) - athopen
#### 🚜 Refactoring
- (**cli**) own tunnel and server lifetime in server::serve (#265) - ([08c8461](https://github.com/haymon-ai/dbmcp/commit/08c846174feb58de2e621c2a184e2a9e87db0f43)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**config**) validate through Config and shrink public interface (#266) - ([5d09a37](https://github.com/haymon-ai/dbmcp/commit/5d09a37ed3436c34a547c8946294d17ae63cd5e5)) - [@athopen](https://github.com/athopen)

- - -

## [v0.15.2](https://github.com/haymon-ai/dbmcp/compare/e17717a3059b4ec33ecf78e7abe0d36938ad0785..v0.15.2) - 2026-10-26
#### Bug Fixes
- (**deps**) bump crypto-bigint and ctutils for RUSTSEC advisories (#262) - ([e17717a](https://github.com/haymon-ai/dbmcp/commit/e17717a3059b4ec33ecf78e7abe0d36938ad0785)) - [@athopen](https://github.com/athopen)

- - -

## [v0.15.1](https://github.com/haymon-ai/dbmcp/compare/3a643969991d5f8fbe4600b1e191640990d23199..v0.15.1) - 2026-10-22
#### Bug Fixes
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**cli**) harden CLI secret handling and boolean flags (#242) - ([3a64396](https://github.com/haymon-ai/dbmcp/commit/3a643969991d5f8fbe4600b1e191640990d23199)) - [@athopen](https://github.com/athopen)
- (**deps**) bump rustls-webpki and webpki roots for emSign advisories (#258) - ([6db2f00](https://github.com/haymon-ai/dbmcp/commit/6db2f0001656dfc7829852e4e87efd8cfcaca382)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**cli**) extract CLI into dbmcp-cli crate (#244) - ([f5beb94](https://github.com/haymon-ai/dbmcp/commit/f5beb94f14178a6e047e22bc4ecb2e8f68745d24)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**server**) deepen pagination into a listing module (#245) - ([c421468](https://github.com/haymon-ai/dbmcp/commit/c42146821ad86abbe722eb665547d5814a1d6c7d)) - [@athopen](https://github.com/athopen)
- (**sqlx-json**) decode rows into cells behind one JSON encoder (#246) - ([a1ccacb](https://github.com/haymon-ai/dbmcp/commit/a1ccacb271a5df613d691d00959d7f9bbf8e08a0)) - [@athopen](https://github.com/athopen)

- - -

## [v0.15.0](https://github.com/haymon-ai/dbmcp/compare/1413a41701a4aa2324ca6d01d5c16b73c8072876..v0.15.0) - 2026-10-17
#### Features
- (**server**) align with rmcp 3.5 and return tool errors in-band (#215) - ([1413a41](https://github.com/haymon-ai/dbmcp/commit/1413a41701a4aa2324ca6d01d5c16b73c8072876)) - [@athopen](https://github.com/athopen)
- (**ssh**) reconnect lost sessions, keep alive and surface tunnel errors (#237) - ([4e33704](https://github.com/haymon-ai/dbmcp/commit/4e3370440482f40bbedd6448d857cbe12e2e3811)) - [@athopen](https://github.com/athopen)
- (**ssh**) verify host keys against known_hosts (#236) - ([7647657](https://github.com/haymon-ai/dbmcp/commit/76476576cda439de61b3ffd0efeb09edf60a27c6)) - [@athopen](https://github.com/athopen)
- (**ssh**) authenticate with private keys (#235) - ([eaf3170](https://github.com/haymon-ai/dbmcp/commit/eaf3170ece0efc54e04ec68e8d109fb595b58a99)) - [@athopen](https://github.com/athopen)
- (**ssh**) tunnel database connections through SSH with password auth (#234) - ([57d78fd](https://github.com/haymon-ai/dbmcp/commit/57d78fdbb9ab3a2a79768058ac148bb9eb6753fb)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**deps**) bump yanked inout 0.2.3 to 0.2.4 (#241) - ([9404699](https://github.com/haymon-ai/dbmcp/commit/94046999f95f47c6ecac0a88f3628f3faf43eb85)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**http**) match allowed origins per port in CORS and rmcp (#217) - ([953d0e4](https://github.com/haymon-ai/dbmcp/commit/953d0e4935a1bbf85a989101387dc4c0cfcea7cc)) - [@athopen](https://github.com/athopen)
- (**tests**) probe DB readiness over TCP (#216) - ([a59829a](https://github.com/haymon-ai/dbmcp/commit/a59829a406605d9b942625afff1a188ca4c837b7)) - [@athopen](https://github.com/athopen)
#### Documentation
- (**ssh**) document SSH tunnel support (#238) - ([53a531e](https://github.com/haymon-ai/dbmcp/commit/53a531ee13764991920142f9b3097a726bfc020e)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**ssh**) drop DB_ prefix from SSH env vars (#240) - ([ba26e67](https://github.com/haymon-ai/dbmcp/commit/ba26e6753139ee07fbbccede5cf1e9e83edc3a45)) - [@athopen](https://github.com/athopen)

- - -

## [v0.14.0](https://github.com/haymon-ai/dbmcp/compare/29f4efa5955c10be6e9b86ab5452d86d133ddb7a..v0.14.0) - 2026-10-15
#### Features
- (**server**) drain connection pools on graceful shutdown (#192) - ([866dd9b](https://github.com/haymon-ai/dbmcp/commit/866dd9bf957599c0214e291eaa6ff6ae105aaf82)) - [@athopen](https://github.com/athopen)
- (**sql-lineage**) add column-level SQL lineage extraction crate (#193) - ([52bf45c](https://github.com/haymon-ai/dbmcp/commit/52bf45c5cd8700004b565258f6e39735c20c9d8a)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**deps**) pin ort to 2.0.0-rc.10 to fix macOS release build - ([94269d5](https://github.com/haymon-ai/dbmcp/commit/94269d5d44ff23e0a632ecc6eb5f12b1288977eb)) - athopen
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**security**) require bearer token for non-loopback HTTP binds - ([3d620f3](https://github.com/haymon-ai/dbmcp/commit/3d620f316c8b7d56a0806ac7508e2010de5f18b2)) - athopen
- (**security**) extend dangerous function deny list - ([2ffc5bc](https://github.com/haymon-ai/dbmcp/commit/2ffc5bc173e219c941ff874b5e205d093b1fc95d)) - athopen
- (**security**) validate statement inside EXPLAIN in readQuery - ([f25da70](https://github.com/haymon-ai/dbmcp/commit/f25da70a7a63d52efe8fff06d075efd09761ee43)) - athopen
- (**security**) enforce single statement in explainQuery - ([eca36f5](https://github.com/haymon-ai/dbmcp/commit/eca36f51dbe7d6b47547136031fdd749f9664307)) - [@athopen](https://github.com/athopen)

- - -

## [v0.13.2](https://github.com/haymon-ai/dbmcp/compare/6fd85824148d5ca4040e838ab52092a9bd820cdb..v0.13.2) - 2026-05-29
#### Refactoring
- (**server**) unify pinned/unpinned request structs (#190) - ([15270df](https://github.com/haymon-ai/dbmcp/commit/15270dfcd9cdc21811fa7854b54e11d9fb23fcba)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**server**) unify list-tool responses into ListEntriesResponse (#189) - ([c3b24c9](https://github.com/haymon-ai/dbmcp/commit/c3b24c98718d54b39788e834047a6d41405b7ab2)) - [@athopen](https://github.com/athopen)
- (**server**) generate slim tool schemas via schemars Transform (#188) - ([5bbb631](https://github.com/haymon-ai/dbmcp/commit/5bbb631fefe8d79d729b7f49a98c5ebac60f74f8)) - [@athopen](https://github.com/athopen)
- centralize shared imports into prelude modules (#186) - ([6fd8582](https://github.com/haymon-ai/dbmcp/commit/6fd85824148d5ca4040e838ab52092a9bd820cdb)) - [@athopen](https://github.com/athopen)

- - -

## [v0.13.1](https://github.com/haymon-ai/dbmcp/compare/b9b095dcb6f6fe1632e324fb1e14ed4ed44adcb2..v0.13.1) - 2026-05-25
#### Continuous Integration
- (**release**) build aarch64-linux natively and pin runner images - ([b9b095d](https://github.com/haymon-ai/dbmcp/commit/b9b095dcb6f6fe1632e324fb1e14ed4ed44adcb2)) - athopen

- - -

## [v0.13.0](https://github.com/haymon-ai/dbmcp/compare/358a25152a3f07bd0ea2f2fdb37cbdc780fb9793..v0.13.0) - 2026-05-25
#### Features
- (**pii**) swap candle NER backend for ONNX Runtime (#179) - ([c4ec38d](https://github.com/haymon-ai/dbmcp/commit/c4ec38d97168c73cad79d04d02ad570eb674fcc3)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) NER organization, NRP & facility entities (#177) - ([965dc89](https://github.com/haymon-ai/dbmcp/commit/965dc89dfab24553eeab3b35ad8a927eb31dbb61)) - [@athopen](https://github.com/athopen)
- (**pii**) optional ML/NER PII pass (person & location) (#174) - ([358a251](https://github.com/haymon-ai/dbmcp/commit/358a25152a3f07bd0ea2f2fdb37cbdc780fb9793)) - [@athopen](https://github.com/athopen)
#### Performance Improvements
- (**pii**) batch NER inference and unify query redaction offload (#185) - ([6dbabc4](https://github.com/haymon-ai/dbmcp/commit/6dbabc45f51132fafac269133124036a9234bfb2)) - [@athopen](https://github.com/athopen)
#### Documentation
- (**pii**) improve NER model download instructions (#183) - ([fcae670](https://github.com/haymon-ai/dbmcp/commit/fcae6709ee74539320be28d426130e935b809024)) - [@athopen](https://github.com/athopen)
- (**pii**) add local NER model setup guide (#180) - ([e72439c](https://github.com/haymon-ai/dbmcp/commit/e72439cf2f8f98be4132283c3c93883f2cc7ddcf)) - [@athopen](https://github.com/athopen)

- - -

## [v0.12.1](https://github.com/haymon-ai/dbmcp/compare/2ab63dbcb935a57a10c1fc12fd2b25710d591eda..v0.12.1) - 2026-05-22
#### Features
- (**pii**) add password-hash recognizer (bcrypt, sha-crypt, argon2) (#172) - ([a3f2607](https://github.com/haymon-ai/dbmcp/commit/a3f2607ba2214f15e89523b0bcee33daf0c2df0a)) - [@athopen](https://github.com/athopen)
- (**pii**) add context-gated date-of-birth recognizer (#169) - ([9f0d5da](https://github.com/haymon-ai/dbmcp/commit/9f0d5dad362343651919c919dc8aee9902525454)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**pii**) redact German postcodes in English-named columns (#171) - ([a49e7c5](https://github.com/haymon-ai/dbmcp/commit/a49e7c5a53ac251d9152db0fe9ddcc62508133b2)) - [@athopen](https://github.com/athopen)
- (**pii**) scope phone detection to international-prefixed numbers (#170) - ([3643aef](https://github.com/haymon-ai/dbmcp/commit/3643aef49eb0e17a41c7c4fddbdd39efb372a026)) - [@athopen](https://github.com/athopen)
- (**pii**) context-gate weak numeric recognizers (#168) - ([2ab63db](https://github.com/haymon-ai/dbmcp/commit/2ab63dbcb935a57a10c1fc12fd2b25710d591eda)) - [@athopen](https://github.com/athopen)

- - -

## [v0.12.0](https://github.com/haymon-ai/dbmcp/compare/aadf0e60353b4df1be4de80f3ae43ae459268642..v0.12.0) - 2026-05-20
#### Features
- (**tools**) split per-database tools into Pinned/Unpinned variants (#167) - ([41b5bfa](https://github.com/haymon-ai/dbmcp/commit/41b5bfadb111ddca00218d8188860822e34e778c)) - [@athopen](https://github.com/athopen)
- (**tools**) hide cross-database tools when a database name is pinned (#165) - ([aadf0e6](https://github.com/haymon-ai/dbmcp/commit/aadf0e60353b4df1be4de80f3ae43ae459268642)) - [@athopen](https://github.com/athopen)

- - -

## [v0.11.1](https://github.com/haymon-ai/dbmcp/compare/298b65533c418f93736fdc53d8d139b64ceba234..v0.11.1) - 2026-05-17
#### Features
- (**pii**) context-aware boost + redactor walker simplifications (#162) - ([298b655](https://github.com/haymon-ai/dbmcp/commit/298b65533c418f93736fdc53d8d139b64ceba234)) - [@athopen](https://github.com/athopen)
- externalize tool descriptions + read-only-aware instructions (#164) - ([27f6b81](https://github.com/haymon-ai/dbmcp/commit/27f6b81e169cc9229f3a7ed79cb29db05e037368)) - [@athopen](https://github.com/athopen)

- - -

## [v0.11.0](https://github.com/haymon-ai/dbmcp/compare/3a93a73bb537c7935dda065298d8d067b33261e7..v0.11.0) - 2026-05-11
#### Features
- (**pii**) add 12 German recognizers (#159) - ([b9365ce](https://github.com/haymon-ai/dbmcp/commit/b9365ce0bb7283dcca016bf3a44371f61313bf02)) - [@athopen](https://github.com/athopen)
- (**pii**) add 3 UK recognizers (#158) - ([324d0ea](https://github.com/haymon-ai/dbmcp/commit/324d0eae988e84afbafef2434c6aed41e4be700d)) - [@athopen](https://github.com/athopen)
- (**pii**) add 5 US recognizers (#157) - ([3a93a73](https://github.com/haymon-ai/dbmcp/commit/3a93a73bb537c7935dda065298d8d067b33261e7)) - [@athopen](https://github.com/athopen)
#### Documentation
- (**crates**) add per-crate READMEs for crates.io (#161) - ([d3b30d6](https://github.com/haymon-ai/dbmcp/commit/d3b30d6129888f95ae1c50e2e8e7472a0d7c1a10)) - [@athopen](https://github.com/athopen)
#### Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) rename recognizer folders + suffixes to ISO 3166-1 alpha-3 (#160) - ([235f25a](https://github.com/haymon-ai/dbmcp/commit/235f25a74a2381713d49fbb767f512c4890d955d)) - [@athopen](https://github.com/athopen)

- - -

## [v0.10.4](https://github.com/haymon-ai/dbmcp/compare/63c6f488f8fd6e8dd28706e0489a614a9e0d0f66..v0.10.4) - 2026-05-11
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) fancy-regex + crypto checksums + recognizer reorg (#156) - ([4ab5b1f](https://github.com/haymon-ai/dbmcp/commit/4ab5b1f970bc087196833caa64c8be83de99c519)) - [@athopen](https://github.com/athopen)
#### Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) restructure module layout and Entity enum (#155) - ([63c6f48](https://github.com/haymon-ai/dbmcp/commit/63c6f488f8fd6e8dd28706e0489a614a9e0d0f66)) - [@athopen](https://github.com/athopen)

- - -

## [v0.10.3](https://github.com/haymon-ai/dbmcp/compare/e2b54c2abcf8b770e3fd259f8be282a10d2a5ac5..v0.10.3) - 2026-05-08
#### Bug Fixes
- (**pii**) gate SIN_CA on keyword context (#150) (#154) - ([f47bdba](https://github.com/haymon-ai/dbmcp/commit/f47bdbabf31698b0ae27983b52d9f168afd10570)) - [@athopen](https://github.com/athopen)
- (**pii**) reject IPv6 false positives on Postgres ::cast operators (#153) - ([e907021](https://github.com/haymon-ai/dbmcp/commit/e90702129fab352db47d5307440dca7324b91772)) - [@athopen](https://github.com/athopen)
- (**pii**) reject VAT false positives on uppercase English words (#152) - ([3b72745](https://github.com/haymon-ai/dbmcp/commit/3b72745ca403c3b57022412d8617738b8ba64b15)) - [@athopen](https://github.com/athopen)
- (**pii**) reject leading-zero phone false positives (#147) (#151) - ([e2b54c2](https://github.com/haymon-ai/dbmcp/commit/e2b54c2abcf8b770e3fd259f8be282a10d2a5ac5)) - [@athopen](https://github.com/athopen)

- - -

## [v0.10.2](https://github.com/haymon-ai/dbmcp/compare/c090cbc7dcddaa7a1bcfe283316a82c55dd35ae8..v0.10.2) - 2026-05-07
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) expand entity catalog + collapse traits to enums (#145) - ([f73cbd5](https://github.com/haymon-ai/dbmcp/commit/f73cbd5ead8bcce80c8660bd8712c24a86af077a)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) rename recognizer module + wire category routing through CLI (#144) - ([c090cbc](https://github.com/haymon-ai/dbmcp/commit/c090cbc7dcddaa7a1bcfe283316a82c55dd35ae8)) - [@athopen](https://github.com/athopen)

- - -

## [v0.10.1](https://github.com/haymon-ai/dbmcp/compare/04eb76107b79d16be34c6e25feb43e09804af470..v0.10.1) - 2026-05-04
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) walk nested json/jsonb leaves during redaction (#142) - ([04eb761](https://github.com/haymon-ai/dbmcp/commit/04eb76107b79d16be34c6e25feb43e09804af470)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**sqlx-json**) numeric precision + null serialization (#141) (#143) - ([fbee0b6](https://github.com/haymon-ai/dbmcp/commit/fbee0b67320732a0175e32d77c7eb30fd1e30bb2)) - [@athopen](https://github.com/athopen)

- - -

## [v0.10.0](https://github.com/haymon-ai/dbmcp/compare/70372acfdf79cda250594f7448476ca22bae3fbd..v0.10.0) - 2026-05-03
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**http**) enforce Origin header server-side via rmcp 1.6.0 (#137) - ([1b93f2f](https://github.com/haymon-ai/dbmcp/commit/1b93f2f43b70f70980db5d0705217f89134da86a)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**pii**) dedicated PII config section with operator selection (#139) - ([247e4b1](https://github.com/haymon-ai/dbmcp/commit/247e4b1a483d62fcf30446c2073a2ffec74263fd)) - [@athopen](https://github.com/athopen)
- (**pii**) regex-based PII redaction crate with opt-in query output filter (#138) - ([8fed895](https://github.com/haymon-ai/dbmcp/commit/8fed89593ee5f2f5990ee4faf79e2eceab6166ac)) - [@athopen](https://github.com/athopen)
#### Documentation
- (**pii**) document PII redaction across user-facing surfaces (#140) - ([7d924e6](https://github.com/haymon-ai/dbmcp/commit/7d924e646b6696eb2a4113f155d75c65a4585e1d)) - [@athopen](https://github.com/athopen)

- - -

## [v0.9.1](https://github.com/haymon-ai/dbmcp/compare/38acda7cc765a844607dbc81fe17288c42954351..v0.9.1) - 2026-04-29
#### Bug Fixes
- (**http**) wire --allowed-hosts into rmcp config (#133) - ([38acda7](https://github.com/haymon-ai/dbmcp/commit/38acda7cc765a844607dbc81fe17288c42954351)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**sanitize**) replace ident validation with quote-only path (#134) - ([838ce68](https://github.com/haymon-ai/dbmcp/commit/838ce68549a6eb0ac71fc03c71c0407296141bb7)) - [@athopen](https://github.com/athopen)

- - -

## [v0.9.0](https://github.com/haymon-ai/dbmcp/compare/97aac8b4a3356bba8bdaa87d17417ec70660016a..v0.9.0) - 2026-04-29
#### Features
- (**list-functions**) search + detailed mode (Postgres, MySQL, MariaDB) (#128) - ([0c1d3d4](https://github.com/haymon-ai/dbmcp/commit/0c1d3d4dfda74ccd7087a411690d71f64497b5a0)) - [@athopen](https://github.com/athopen)
- (**list-matviews**) search + detailed mode (Postgres) (#131) - ([3e44ea5](https://github.com/haymon-ai/dbmcp/commit/3e44ea565316389e058f866f4d5c49a35e063365)) - [@athopen](https://github.com/athopen)
- (**list-procedures**) search + detailed mode (Postgres, MySQL, MariaDB) (#129) - ([0e51fdc](https://github.com/haymon-ai/dbmcp/commit/0e51fdce8bb3c24520b586f11650e003f6654351)) - [@athopen](https://github.com/athopen)
- (**list-triggers**) add search + detailed mode across backends (#127) - ([7389d77](https://github.com/haymon-ai/dbmcp/commit/7389d777c1d2c5525e2e0730f6885678852ee985)) - [@athopen](https://github.com/athopen)
- (**list-views**) search + detailed mode across backends (#130) - ([6dd4b47](https://github.com/haymon-ai/dbmcp/commit/6dd4b4708d9e81eb9dbcb21c00552f9911c8ebd0)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) enrich listTables with search/detailed, drop getTableSchema (#126) - ([97aac8b](https://github.com/haymon-ai/dbmcp/commit/97aac8b4a3356bba8bdaa87d17417ec70660016a)) - [@athopen](https://github.com/athopen)
#### Documentation
- add missing schema-discovery tools, polish README - ([d94278a](https://github.com/haymon-ai/dbmcp/commit/d94278a410b1c8bb5edc37cb18a29579419d0473)) - athopen

- - -

## [v0.8.0](https://github.com/haymon-ai/dbmcp/compare/52f9bad70438aa19032118b2a8b0368cd62f44a2..v0.8.0) - 2026-04-23
#### Features
- (**tools**) default `database` to configured --db-name when omitted (#121) - ([1492f28](https://github.com/haymon-ai/dbmcp/commit/1492f28d718e5780cad576b0ef910a53e3839d5c)) - [@athopen](https://github.com/athopen)
- (**tools**) add schema object discovery tools - ([52f9bad](https://github.com/haymon-ai/dbmcp/commit/52f9bad70438aa19032118b2a8b0368cd62f44a2)) - athopen
#### Bug Fixes
- (**deps**) bump rustls-webpki to 0.103.13 for RUSTSEC-2026-0104 (#124) - ([d5f1e77](https://github.com/haymon-ai/dbmcp/commit/d5f1e7793d9637a42190ec4f3eba461da821af35)) - [@athopen](https://github.com/athopen)
#### Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) rename to dbmcp (#125) - ([3cbfb2e](https://github.com/haymon-ai/dbmcp/commit/3cbfb2e830ba5fbca6247e8a64cf454a028e7bd4)) - [@athopen](https://github.com/athopen)

- - -

## [v0.7.0](https://github.com/haymon-ai/database-mcp/compare/3026a0304d1cdc444dfe6100f28138b9043d48e5..v0.7.0) - 2026-04-20
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**tools**) cursor pagination for list_* and read_query (#118) - ([30cb5cc](https://github.com/haymon-ai/database-mcp/commit/30cb5cc5ef383df13f2503f0b05a21659fe34854)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**deps**) update all dependencies to latest compatible versions (#115) (#115) - ([2463d1d](https://github.com/haymon-ai/database-mcp/commit/2463d1d99fed863bb57c056f25e4e71a231edb69)) - [@athopen](https://github.com/athopen)
- (**temporal**) decode date/time columns instead of returning null (#119) - ([17a3057](https://github.com/haymon-ai/database-mcp/commit/17a30575ee645995b2ab3e25c5fa46dc227f5313)) - [@athopen](https://github.com/athopen)
#### Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) (**api**) camelCase tool names and compact property keys (#120) - ([f56e3cd](https://github.com/haymon-ai/database-mcp/commit/f56e3cd59f8d8417333be3801a615611477fe831)) - [@athopen](https://github.com/athopen)
- (**errors**) replace monolithic AppError with per-crate SqlError (#116) - ([7fcb496](https://github.com/haymon-ai/database-mcp/commit/7fcb49668d6545135c25052046cd0b95d03e4dec)) - [@athopen](https://github.com/athopen)
- (**sql**) simplify Connection trait and harden sanitize module (#113) - ([3026a03](https://github.com/haymon-ai/database-mcp/commit/3026a0304d1cdc444dfe6100f28138b9043d48e5)) - [@athopen](https://github.com/athopen)

- - -

## [v0.6.4](https://github.com/haymon-ai/database-mcp/compare/24c25c2ed2f77c798fa415fcae311681f0427da7..v0.6.4) - 2026-04-15
#### Bug Fixes
- (**deps**) bump rustls-webpki to 0.103.12 (#112) - ([24c25c2](https://github.com/haymon-ai/database-mcp/commit/24c25c2ed2f77c798fa415fcae311681f0427da7)) - [@athopen](https://github.com/athopen)

- - -

## [v0.6.3](https://github.com/haymon-ai/database-mcp/compare/9f7aa3f88f43d033cf7f82545704dec88597a1a4..v0.6.3) - 2026-04-14
#### Features
- (**tools**) add display title to every MCP tool (#108) - ([c451823](https://github.com/haymon-ai/database-mcp/commit/c451823b9a2df550d346a7f650e4abffb8a5f2c3)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**install**) no-op when already on latest version (#106) (#109) - ([de58eaf](https://github.com/haymon-ai/database-mcp/commit/de58eafb218495b0848fb151a1c09371e21e4c32)) - [@athopen](https://github.com/athopen)
- (**tools**) omit input_schema for list_databases (#107) - ([46e19ba](https://github.com/haymon-ai/database-mcp/commit/46e19bafe2e7572dc4676d2e5f9babd776478b29)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**commands**) scope db args to transport subcommands (#103) - ([9f7aa3f](https://github.com/haymon-ai/database-mcp/commit/9f7aa3f88f43d033cf7f82545704dec88597a1a4)) - [@athopen](https://github.com/athopen)

- - -

## [v0.6.2](https://github.com/haymon-ai/database-mcp/compare/80f716f9f927484b61acbd0e7c78b6818c243955..v0.6.2) - 2026-04-12
#### Features
- (**install**) add one-liner install scripts for macOS, Linux, and Windows (#100) - ([b9a11d0](https://github.com/haymon-ai/database-mcp/commit/b9a11d0f47c1101d76deef4f5bd9e8b78d75fb12)) - [@athopen](https://github.com/athopen)
- (**release**) add macOS and Windows builds (#96) (#99) - ([04a17aa](https://github.com/haymon-ai/database-mcp/commit/04a17aa5060debd10f423e3e514b1748f6cca4e4)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**deps**) update rand 0.10.0 to 0.10.1 (RUSTSEC-2026-0097) (#92) - ([c5ba04d](https://github.com/haymon-ai/database-mcp/commit/c5ba04d6bb9d9df789eef2fbebb8a685bdab8ae0)) - [@athopen](https://github.com/athopen)
#### Documentation
- (**tools**) improve MCP tool descriptions with structured XML sections (#94) - ([330a822](https://github.com/haymon-ai/database-mcp/commit/330a822dcd4acabb22affe9d7cf9035157dbc038)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**server**) relocate Server wrapper to server crate (#88) - ([fe4a9e7](https://github.com/haymon-ai/database-mcp/commit/fe4a9e7c846e6c74ed70337fd015ba763a0b8630)) - [@athopen](https://github.com/athopen)
- (**sql**) unify connection management and add comprehensive tests (#89) - ([c894019](https://github.com/haymon-ai/database-mcp/commit/c894019b33624f3f4276cee0ec548bc92ad573c9)) - [@athopen](https://github.com/athopen)

- - -

## [v0.6.1](https://github.com/haymon-ai/database-mcp/compare/45f73a649ffce25cd1e17b3ff24e6b2c1d8971b8..v0.6.1) - 2026-04-10
#### Features
- (**ci**) automate release publishing to ghcr.io, MCP Registry, and crates.io (#86) - ([45f73a6](https://github.com/haymon-ai/database-mcp/commit/45f73a649ffce25cd1e17b3ff24e6b2c1d8971b8)) - [@athopen](https://github.com/athopen)
#### Documentation
- add code of conduct - ([7d8b740](https://github.com/haymon-ai/database-mcp/commit/7d8b740de8926d04461b8fc35d7f7c576ed4e3f5)) - [@athopen](https://github.com/athopen)
#### Refactoring
- (**handlers**) replace rmcp tool macros with per-tool ZSTs (#87) - ([024a4e9](https://github.com/haymon-ai/database-mcp/commit/024a4e902c30c5a39fa540c4b06716e99f644c3d)) - [@athopen](https://github.com/athopen)
- (**server**) drop unused From impls for ServerHandler - ([2860656](https://github.com/haymon-ai/database-mcp/commit/28606562977a48446bec1b534dd1950ad0e5dabd)) - athopen

- - -

## [v0.6.0](https://github.com/haymon-ai/database-mcp/compare/2e442034fb521424e209c3498b192dd55d328d9a..v0.6.0) - 2026-04-08
#### Features
- defer database connection via lazy pool initialization (#81) (#84) - ([34b0d56](https://github.com/haymon-ai/database-mcp/commit/34b0d5671bebfa56481c6b0d01932d0d5e31d475)) - [@athopen](https://github.com/athopen)
- add structured output schemas for all MCP tools (#83) - ([9ba8430](https://github.com/haymon-ai/database-mcp/commit/9ba84308782ffb048b4003d1eaa23ed402ab4539)) - [@athopen](https://github.com/athopen)
- add explain_query tool for execution plan analysis (#77) - ([6f255e0](https://github.com/haymon-ai/database-mcp/commit/6f255e0a27cbdf8ec2e95a4b120b891e9a1c3b7b)) - [@athopen](https://github.com/athopen)
- add drop_table tool (#76) - ([e505e74](https://github.com/haymon-ai/database-mcp/commit/e505e74feb38d1c1a954183e3c340a857b090826)) - [@athopen](https://github.com/athopen)
- add drop_database tool (#72) (#75) - ([c564dc8](https://github.com/haymon-ai/database-mcp/commit/c564dc8417da4250670daf139e9fb777b753aa3c)) - [@athopen](https://github.com/athopen)
- add per-query execution timeout with 30s default (#69) - ([697f70a](https://github.com/haymon-ai/database-mcp/commit/697f70ab35f9846114ebbf16850f0fbb23216802)) - [@athopen](https://github.com/athopen)
- add connection timeout and pool lifecycle defaults (#68) - ([2e44203](https://github.com/haymon-ai/database-mcp/commit/2e442034fb521424e209c3498b192dd55d328d9a)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- update yanked fastrand 2.4.0 to 2.4.1 (#79) - ([861d9ff](https://github.com/haymon-ai/database-mcp/commit/861d9ff65e833d44222643a56ecbecbe272db8a5)) - [@athopen](https://github.com/athopen)

- - -

## [v0.5.2](https://github.com/haymon-ai/database-mcp/compare/3c220fc3609b344e1c371fba68a27b6bbd0401a6..v0.5.2) - 2026-04-06
#### Features
- extend server info with full Implementation metadata (#66) - ([df4b47f](https://github.com/haymon-ai/database-mcp/commit/df4b47fa19fd537f1971173245709d25b1949935)) - [@athopen](https://github.com/athopen)
#### Refactoring
- migrate functional tests to MCP tool layer (#67) (#67) - ([5c75d8f](https://github.com/haymon-ai/database-mcp/commit/5c75d8f8164acabbd536c38ddd78ca309010e661)) - [@athopen](https://github.com/athopen)
- replace schemars description attributes with doc comments (#64) - ([398b9ae](https://github.com/haymon-ai/database-mcp/commit/398b9aeccbaadecf4cfd8224e5561d79b1fcd437)) - [@athopen](https://github.com/athopen)
- introduce SQLite-local request types without database_name (#63) - ([c7b1f2a](https://github.com/haymon-ai/database-mcp/commit/c7b1f2acbb7663e2f9ea88db6e8f4f10a7babd8b)) - [@athopen](https://github.com/athopen)
- restructure crate architecture and use rmcp tool macros (#62) - ([beb2ce9](https://github.com/haymon-ai/database-mcp/commit/beb2ce9e4b942c3ac57a9d7cf95870ec1c01e551)) - [@athopen](https://github.com/athopen)
- modularize binary crate into focused modules (#61) - ([f5b0f0f](https://github.com/haymon-ai/database-mcp/commit/f5b0f0fd5d8e50898787aebf18c728bc2811711f)) - [@athopen](https://github.com/athopen)

- - -

## [v0.5.1](https://github.com/haymon-ai/database-mcp/compare/9c5b55a15ab4dc0c17a45fdfbd21ac886334061b..v0.5.1) - 2026-04-01
#### Refactoring
- add database-mcp- prefix to all workspace crate names (#52) - ([9c5b55a](https://github.com/haymon-ai/database-mcp/commit/9c5b55a15ab4dc0c17a45fdfbd21ac886334061b)) - [@athopen](https://github.com/athopen)

- - -

## [v0.5.0](https://github.com/haymon-ai/database-mcp/compare/bb911f876d63a074c009a3050dc3f6241e9dd0a9..v0.5.0) - 2026-04-01
#### Features
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) add Docker image and CI pipeline (#51) - ([692df00](https://github.com/haymon-ai/database-mcp/commit/692df0074efdbb9a73a139dfafb8ae9ce5d87282)) - [@athopen](https://github.com/athopen)
- add glama.json for Glama MCP registry - ([9640a97](https://github.com/haymon-ai/database-mcp/commit/9640a97856de2dd15ab76a72ceec84f553973a86)) - [@athopen](https://github.com/athopen)
- add server.json for Official MCP Registry publishing - ([bb911f8](https://github.com/haymon-ai/database-mcp/commit/bb911f876d63a074c009a3050dc3f6241e9dd0a9)) - [@athopen](https://github.com/athopen)

- - -

## [v0.4.0](https://github.com/haymon-ai/database/compare/f9bfb9d2c32078499027fe0fe63fe646c5217af3..v0.4.0) - 2026-03-31
#### Features
- add security policy, Dependabot config, and audit workflow (#39) - ([1a2f8a6](https://github.com/haymon-ai/database/commit/1a2f8a65030f8537b1b8861a2e9b3bbe4423e292)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- (**docs**) correct download URLs in installation guide - ([17cbf70](https://github.com/haymon-ai/database/commit/17cbf707febeec2fb61b28e9d3333b778db85e52)) - [@athopen](https://github.com/athopen)
- use official cocogitto recipe for Cargo version bumping - ([3d6739d](https://github.com/haymon-ai/database/commit/3d6739d6b3e703ad4b5356ba60ad0c8f2d0c8823)) - [@athopen](https://github.com/athopen)
#### Refactoring
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) restructure into multi-crate workspace (#50) - ([69b3584](https://github.com/haymon-ai/database/commit/69b3584117727b9e6cc1a186931b6034fe5aab80)) - [@athopen](https://github.com/athopen)
- flatten tool dispatch by inlining forwarding layer into handlers (#49) - ([d2be107](https://github.com/haymon-ai/database/commit/d2be107a36fd8577c97c27b238b8edfdfe21abb9)) - [@athopen](https://github.com/athopen)
- ![BREAKING](https://img.shields.io/badge/BREAKING-red) merge get_table_schema and get_table_schema_with_relations into single tool (#48) - ([b1410be](https://github.com/haymon-ai/database/commit/b1410be4717069f01a98db0414ada12884e67085)) - [@athopen](https://github.com/athopen)

- - -

## [v0.3.1](https://github.com/haymon-ai/database/compare/47bbb336670cdc0e4542b10f3ff9c74614017644..v0.3.1) - 2026-03-29
#### Features
- add structured GitHub issue templates for docs and regressions - ([47bbb33](https://github.com/haymon-ai/database/commit/47bbb336670cdc0e4542b10f3ff9c74614017644)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- use Default + field mutation for StreamableHttpServerConfig - ([bac1804](https://github.com/haymon-ai/database/commit/bac1804ce9775646448f87ed294e6e9d21a31ecf)) - [@athopen](https://github.com/athopen)

- - -

## [v0.3.0](https://github.com/haymon-ai/database/compare/ae40099963bd50181fd76fbd0a61b207d5f4ccda..v0.3.0) - 2026-03-29
#### Features
- add MCP tool annotations (readOnlyHint, destructiveHint, etc.) (#37) - ([261bede](https://github.com/haymon-ai/database/commit/261bedef8acd413c0d62b41a59bc2ab9e1252782)) - [@athopen](https://github.com/athopen)
- include server name and version in ServerInfo (#35) (#36) - ([071b4b7](https://github.com/haymon-ai/database/commit/071b4b7f89518b2b69c63fabc70e4549ae00723e)) - [@athopen](https://github.com/athopen)
- dynamic tool registration based on backend and read-only flag (#32) - ([ae40099](https://github.com/haymon-ai/database/commit/ae40099963bd50181fd76fbd0a61b207d5f4ccda)) - [@athopen](https://github.com/athopen)
#### Bug Fixes
- use correct cocogitto authors config syntax - ([08f96a7](https://github.com/haymon-ai/database/commit/08f96a7f8cc249d7b25c5c429c83dfd327f75d1a)) - [@athopen](https://github.com/athopen)
#### Documentation
- add demo gif to README - ([b2f6b5a](https://github.com/haymon-ai/database/commit/b2f6b5a9a2b923d543d9d03d6c5eb1c238db1081)) - [@athopen](https://github.com/athopen)

- - -

## [v0.2.0](https://github.com/haymon-ai/database/compare/e00e191f7f1cfba9099d1db00469c9f365b5de6c..v0.2.0) - 2026-03-29
#### Features
- add --version flag and version subcommand (#31) - ([4d69220](https://github.com/haymon-ai/database/commit/4d69220685b98ccd296941994fd44a36386bdc82)) - Andreas Penz
#### Documentation
- add Fumadocs documentation site with GitHub Pages deployment (#29) - ([9f2f366](https://github.com/haymon-ai/database/commit/9f2f3663b92cd7e79459ff727d5d4d537528ab64)) - Andreas Penz
#### Refactoring
- rename sql-mcp to database-mcp (#28) - ([bc47f65](https://github.com/haymon-ai/database/commit/bc47f65e63e51f68de7e11f0fc7ae4198d0e25b7)) - Andreas Penz

- - -

Changelog generated by [cocogitto](https://github.com/cocogitto/cocogitto).