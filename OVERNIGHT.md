# Operação Overnight • Costa Livre 2 Launcher

- O redesenho e a instalação existente foram preservados; branch separada da main.
- Corrigida a revalidação desnecessária do executável e de arquivos Unity durante redesenhos de progresso. O cache dura até 700 ms e é invalidado na ativação dos pacotes; jogar/reparar ainda valida na hora.
- Linux: 48 testes passaram, incluindo um teste de interface Slint. Falta teste nativo Windows e medição de I/O/CPU no hardware do jogador.
- Próximos: segurança da recuperação, sinalização de erros e feedback do download; sem mudar arquivos válidos do jogador.

- Segunda rodada: ação principal durante consulta de releases diz Jogar quando o clique abre a versão instalada; atalho não tenta iniciar o jogo durante ativação.

- Terceira rodada: progresso passa a mostrar velocidade medida e previsão aproximada somente com amostras suficientes; instalação e verificação SHA continuam intactas.

- Uma falha ao sincronizar o pacote atualizado em disco agora aciona a limpeza da versão não publicada, sem remover a versão ativa. Pendente validar com falha real de volume em Windows.

- Verificação desta rodada: 49 testes Linux, incluindo interface; sem teste de falha física de I/O ou execução Windows.

- Ativação/restauração: os registros são ordenados pelo identificador numérico, mesmo se um registro antigo tiver nome sem zeros à esquerda. Empates preferem o nome canônico. Teste de regressão Linux, além da suíte do launcher; execução Windows pendente.

- Backup antes da restauração: recusa perfil, saves e destino redirecionados detectáveis; confere o tamanho antes de abrir, no descritor e durante a cópia. Arquivo crescente não passa do limite por arquivo mais um byte, e tamanho divergente aborta a restauração em vez de ativar outra versão com backup parcial. Regressões Linux para arquivos de tamanho variável e destino simbólico. Não substitui a proteção do perfil do próprio jogo; Windows ainda precisa de teste nativo.

- Cancelamento do download: verifica antes de consultar a rede e novamente ao receber a resposta, inclusive se o cancelamento disputar com o último bloco. Um download integral exige HTTP 200, além das verificações já existentes de tamanho e SHA-256. Regressão cobre cancelamento antes de iniciar e no instante em que o resultado fica pronto; Windows nativo pendente.

- Verificação de instalação: exige o tamanho exato ao calcular cada SHA-256. Uma mudança de tamanho durante a leitura aborta a instalação ou reparo, sem continuar lendo um arquivo que cresce. Teste cobre leitura exata, truncamento, entrada contínua e cancelamento. Suíte Linux: 54 testes; Windows nativo ainda pendente.

- Sincronização de amigos: o launcher só limpa um pedido cuja criação conseguiu reservar. Ao cancelar, não inicia leitura nova e encerra o processo auxiliar que criou antes de remover a resposta. A lista existente não é trocada por uma resposta cancelada. Os 56 testes Linux passaram; integração com Unity Friends e Windows nativo continuam pendentes.
