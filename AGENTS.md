# Regras de desenvolvimento do launcher

## Plataformas obrigatórias

- Toda mudança no launcher deve manter o suporte a **Windows x64 e Linux x64**. Xbox e mobile não fazem parte do escopo.
- Instalação, atualização do jogo, reparo, rollback, abertura do executável e integração com Amigos devem continuar funcionais nos dois sistemas. Não desabilite uma função em um sistema só para fazer a compilação passar.
- Separe diferenças de plataforma da lógica compartilhada. Use caminhos e APIs nativas adequadas a cada sistema, sem presumir separadores, permissões de execução ou gerenciamento de processos do outro.
- Preserve os formatos de distribuição existentes: ZIP do jogo no Windows e TAR.GZ no Linux. Valide seleção por plataforma, integridade do pacote, instalação interrompida e preservação da versão anterior e dos saves.

## Validação antes de concluir

- Para mudanças de código, rode os testes relevantes e confirme as builds **Build launcher Windows** e **Build launcher Linux** no GitHub Actions. Adicione testes de regressão para diferenças de plataforma quando aplicável.
- Se alguma build ou teste não puder ser executado, registre qual validação ficou pendente. Não declare compatibilidade confirmada se só um sistema foi validado.
