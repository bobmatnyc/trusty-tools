Changed

- The first registration of a project (`project_register`, `tm projects register`, `tm project init`, or a session start that registers its checkout) creates the project's search index and queues its first build once (#14528). A repeated registration builds nothing. When the index cannot be created, the registration still succeeds and names `trusty-search index <path>`. A project registered before it is cloned is told that no index was built.
